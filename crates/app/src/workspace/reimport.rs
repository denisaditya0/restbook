//! Re-import a document over the collection it already made: compare off the UI
//! thread, show what would change, and write nothing until the user agrees.
//!
//! The engine half is `core::import::openapi::reimport`; this module is the seam
//! that decides when it applies and the dialog that reviews its answer.

use std::rc::Rc;
use std::sync::Arc;

use gpui_kit::component::button::*;
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::dialog::DialogFooter;
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::{h_flex, v_flex, Disableable as _, WindowExt as _};
use gpui_kit::*;

use restbook_core::import::openapi::{self, Change, ChangeKind, Filled, Reimport};
use restbook_core::{Collection, Store};

use crate::notice::Notice;
use crate::panels::collections::Destination;
use crate::theme::{Metrics, Palette};

use super::import::REPORT_ROW_LIMIT;
use super::Workspace;

/// A document applied over the collection it updates, waiting for the review
/// dialog's answer. Kept on the workspace because the content closure is rebuilt
/// on every notify, the same reason a pending import is parked there.
pub(super) struct PendingReimport {
    file: String,
    plan: Reimport,
    /// One entry per change, in `plan.changes` order: what *Update* writes. Every
    /// change starts ticked, so the dialog asks the user to decline, not to opt
    /// in to each row.
    selected: Vec<bool>,
}

impl PendingReimport {
    fn new(file: String, plan: Reimport) -> Self {
        let selected = vec![true; plan.changes.len()];
        Self {
            file,
            plan,
            selected,
        }
    }

    /// The line above the rows, counting what is still ticked.
    fn summary(&self) -> String {
        summary_of(&self.plan, &self.selected)
    }

    /// The quiet line under the title: the file, and what is still ticked.
    /// Saying "nothing selected" keeps the line from collapsing when every box
    /// is cleared.
    fn subtitle(&self) -> String {
        let summary = if self.selected_count() == 0 {
            "nothing selected".to_owned()
        } else {
            self.summary()
        };
        format!("{:?} · {summary}", self.file)
    }

    fn total(&self) -> usize {
        self.plan.changes.len()
    }

    fn selected_count(&self) -> usize {
        self.selected.iter().filter(|selected| **selected).count()
    }

    fn all_selected(&self) -> bool {
        self.selected.iter().all(|selected| *selected)
    }

    fn any_selected(&self) -> bool {
        self.selected.iter().any(|selected| *selected)
    }

    fn is_selected(&self, index: usize) -> bool {
        self.selected.get(index).copied().unwrap_or(false)
    }

    fn set(&mut self, index: usize, on: bool) {
        if let Some(selected) = self.selected.get_mut(index) {
            *selected = on;
        }
    }

    fn set_all(&mut self, on: bool) {
        self.selected.fill(on);
    }
}

/// Write the merged collection. The one store write a re-import makes.
pub(super) fn save_plan(store: &dyn Store, collection: &Collection) -> Result<(), String> {
    store
        .save_collection(collection)
        .map_err(|error| error.to_string())
}

/// What applying the ticked `accepted` rows does, in the words the dialog and
/// the notice share.
fn summary_of(plan: &Reimport, accepted: &[bool]) -> String {
    let mut added = 0;
    let mut filled = 0;
    for (index, change) in plan.changes.iter().enumerate() {
        if !accepted.get(index).copied().unwrap_or(false) {
            continue;
        }
        match change.kind {
            ChangeKind::Added => added += 1,
            ChangeKind::Updated(_) => filled += 1,
        }
    }
    let plural = |count: usize| if count == 1 { "" } else { "s" };
    let mut parts = Vec::new();
    if added > 0 {
        parts.push(format!("{added} new operation{}", plural(added)));
    }
    if filled > 0 {
        parts.push(format!("{filled} filled in"));
    }
    if !plan.skipped.is_empty() {
        parts.push(format!("{} skipped", plan.skipped.len()));
    }
    parts.join(", ")
}

/// One operation in the review: its tick, its method and path (the identity the
/// document was matched by), the request name under it, and a pill naming what
/// the row would write.
fn change_row(
    index: usize,
    change: &Change,
    selected: bool,
    workspace: &Entity<Workspace>,
    palette: &Palette,
    metrics: Metrics,
) -> AnyElement {
    let mut path = div()
        .text_sm()
        .truncate()
        .font_family(palette.mono_font.clone());
    let mut name = div().text_xs().truncate();
    if selected {
        path = path.text_color(palette.foreground);
        name = name.text_color(palette.muted);
    } else {
        path = path.text_color(palette.subtle);
        name = name.text_color(palette.subtle);
    }

    // The pill says what the change is in words; the tint only reinforces it.
    let (label, tint) = match &change.kind {
        ChangeKind::Added => ("New".to_owned(), palette.success),
        ChangeKind::Updated(parts) => (format!("+ {}", parts_of(parts)), palette.warning),
    };
    let pill = div()
        .flex_none()
        .px(px(metrics.space_xs))
        .py(px(1.))
        .rounded_sm()
        .bg(palette.list_hover)
        .text_size(px(metrics.font_badge))
        .text_color(tint)
        .child(label);

    h_flex()
        .gap(px(metrics.space_sm))
        .items_center()
        .py(px(metrics.space_1p5))
        .child(
            Checkbox::new(("reimport-row", index))
                .checked(selected)
                .on_change({
                    let workspace = workspace.clone();
                    move |checked: &bool, _, cx| {
                        workspace.update(cx, |this, cx| {
                            if let Some(pending) = this.reimport_pending.as_mut() {
                                pending.set(index, *checked);
                            }
                            cx.notify();
                        });
                    }
                }),
        )
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .gap(px(2.))
                .child(
                    h_flex()
                        .gap(px(metrics.space_xs))
                        .items_center()
                        .child(
                            div()
                                .flex_none()
                                .text_size(px(metrics.font_badge))
                                .font_weight(FontWeight::BOLD)
                                .text_color(palette.method(change.method))
                                .child(change.method.as_str()),
                        )
                        .child(path.child(change.path.clone())),
                )
                .child(name.child(change.name.clone())),
        )
        .child(pill)
        .into_any_element()
}

/// The change rows, capped the way the import report is, because a document can
/// name thousands of operations and one line each will not do.
///
/// Each row owns its tick; select-all is the only way to reach a row past the
/// cap, which is why the dialog counts the rest.
fn changes_list(
    pending: &PendingReimport,
    workspace: &Entity<Workspace>,
    palette: &Palette,
    metrics: Metrics,
) -> AnyElement {
    let mut list = v_flex().gap(px(metrics.space_xs));
    for (index, change) in pending
        .plan
        .changes
        .iter()
        .take(REPORT_ROW_LIMIT)
        .enumerate()
    {
        list = list.child(change_row(
            index,
            change,
            pending.is_selected(index),
            workspace,
            palette,
            metrics,
        ));
    }
    if pending.total() > REPORT_ROW_LIMIT {
        list = list.child(div().text_xs().text_color(palette.subtle).child(format!(
            "and {} more, covered by Select all",
            pending.total() - REPORT_ROW_LIMIT
        )));
    }
    div()
        .max_h(px(metrics.row_height * 8.))
        .overflow_y_scrollbar()
        .child(list)
        .into_any_element()
}

fn parts_of(parts: &[Filled]) -> String {
    parts
        .iter()
        .map(|part| match part {
            Filled::Params => "params",
            Filled::Body => "body",
        })
        .collect::<Vec<_>>()
        .join(", ")
}

impl Workspace {
    /// Compare `document` with the collection `target` names, off the UI thread,
    /// then let the user review what it would change before anything is written.
    pub(super) fn reimport_document(
        &mut self,
        file: String,
        document: Arc<str>,
        target: Destination,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.show_import_busy(
            "Updating",
            &file,
            "Comparing with the collection",
            None,
            window,
            cx,
        );
        let store = self.store.clone();
        cx.spawn_in(window, async move |workspace, cx| {
            let plan = cx
                .background_spawn(async move {
                    let collections = store.collections().map_err(|error| error.to_string())?;
                    let Some(collection) =
                        collections.iter().find(|each| each.id == target.collection)
                    else {
                        return Err("the destination is gone.".to_owned());
                    };
                    openapi::reimport(&document, collection).map_err(|error| error.to_string())
                })
                .await;
            workspace
                .update_in(cx, |this, window, cx| {
                    this.finish_reimport(plan, file, window, cx)
                })
                .ok();
        })
        .detach();
    }

    /// The change set is ready: an empty one is the idempotent case and needs no
    /// dialog, and anything else is reviewed before the store is touched.
    fn finish_reimport(
        &mut self,
        plan: Result<Reimport, String>,
        file: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.end_import_busy(window, cx);
        let plan = match plan {
            Ok(plan) => plan,
            Err(error) => {
                self.notice(
                    &Notice::Failed(format!("Could not update from {file:?}: {error}").into()),
                    cx,
                );
                return;
            }
        };
        if plan.changes.is_empty() {
            self.notice(
                &Notice::Done(
                    format!(
                        "{file:?} already matches {:?}; nothing to update.",
                        plan.collection.name
                    )
                    .into(),
                ),
                cx,
            );
            return;
        }
        self.reimport_pending = Some(PendingReimport::new(file, plan));
        self.open_reimport_dialog(window, cx);
    }

    /// Show what applying the document changes, and write nothing until the user
    /// says so. The rows are the change set the engine returned; the store write
    /// happens on the confirm, in [`Self::apply_reimport`].
    pub(crate) fn open_reimport_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.reimport_pending.is_none() {
            return;
        }
        let workspace = cx.entity();
        let palette = Palette::new(cx);
        let metrics = Metrics::current(cx);

        // The footer button and Enter read the ticks at the click. With nothing
        // ticked there is nothing to write, so the click keeps the dialog up.
        type Confirm = Rc<dyn Fn(&mut Window, &mut App) -> bool>;
        let confirm_workspace = workspace.clone();
        let confirm: Confirm = Rc::new(move |window, cx| {
            let ticked = confirm_workspace
                .read(cx)
                .reimport_pending
                .as_ref()
                .is_some_and(|pending| pending.selected_count() > 0);
            if !ticked {
                return false;
            }
            let workspace = confirm_workspace.clone();
            window.defer(cx, move |window, cx| {
                workspace.update(cx, |workspace, cx| {
                    if let Some(pending) = workspace.reimport_pending.take() {
                        workspace.apply_reimport(pending, window, cx);
                    }
                });
            });
            true
        });
        let for_button = confirm.clone();
        let for_ok = confirm.clone();

        window.open_dialog(cx, move |dialog, _window, cx| {
            // Rebuilt on every notify, so the ticks are read here rather than
            // captured when the dialog opened.
            let this = workspace.read(cx);
            let Some(pending) = this.reimport_pending.as_ref() else {
                return dialog;
            };
            let title = format!("Update {:?}?", pending.plan.collection.name);
            let subtitle = pending.subtitle();
            let total = pending.total();
            let selected = pending.selected_count();
            let all = pending.all_selected();
            let any = pending.any_selected();

            let select_all = Checkbox::new("reimport-select-all")
                .label("Select all")
                .checked(all)
                .indeterminate(!all && any)
                .on_change({
                    let workspace = workspace.clone();
                    move |checked: &bool, _, cx| {
                        workspace.update(cx, |this, cx| {
                            if let Some(pending) = this.reimport_pending.as_mut() {
                                pending.set_all(*checked);
                            }
                            cx.notify();
                        });
                    }
                });
            let toolbar = h_flex()
                .items_center()
                .justify_between()
                .child(select_all)
                .child(
                    div()
                        .text_xs()
                        .text_color(palette.muted)
                        .child(format!("{selected} of {total} selected")),
                );

            let cancel_workspace = workspace.clone();
            let cancel = Button::new("reimport-cancel")
                .label("Cancel")
                .ghost()
                .on_click(move |_, window, cx| {
                    cancel_workspace.update(cx, |workspace, _cx| {
                        workspace.reimport_pending = None;
                    });
                    window.close_dialog(cx);
                });
            let update = Button::new("reimport-confirm")
                .label("Update")
                .primary()
                .disabled(selected == 0)
                .on_click({
                    let confirm = for_button.clone();
                    move |_, window, cx| {
                        if confirm(window, cx) {
                            window.close_dialog(cx);
                        }
                    }
                });

            dialog
                .title(title)
                .w(px(640.))
                .child(
                    v_flex()
                        .gap(px(metrics.space_sm))
                        .py(px(metrics.space_sm))
                        .child(div().text_xs().text_color(palette.subtle).child(subtitle))
                        .child(toolbar)
                        .child(changes_list(pending, &workspace, &palette, metrics))
                        .child(div().text_xs().text_color(palette.subtle).child(
                            "Only missing rows and bodies are added; nothing is overwritten.",
                        )),
                )
                .footer(DialogFooter::new().child(cancel).child(update))
                .on_ok({
                    let confirm = for_ok.clone();
                    move |_, window, cx| confirm(window, cx)
                })
        });
    }

    /// Write the merged collection. A re-import only ever adds, so this is the
    /// one write; the panes reload afterwards exactly as they do after an import.
    fn apply_reimport(
        &mut self,
        pending: PendingReimport,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let PendingReimport {
            file,
            plan,
            selected,
        } = pending;
        let notice = format!(
            "Updated {:?}: {}",
            plan.collection.name,
            summary_of(&plan, &selected)
        );
        let collection = plan.apply(&selected);
        self.show_import_busy("Updating", &file, "Saving", None, window, cx);
        let store = self.store.clone();
        cx.spawn_in(window, async move |workspace, cx| {
            let saved = cx
                .background_spawn(async move { save_plan(store.as_ref(), &collection) })
                .await;
            workspace
                .update_in(cx, |this, window, cx| {
                    this.end_import_busy(window, cx);
                    match saved {
                        Ok(()) => {
                            log::debug!(target: "restbook_app::ui", "reimport: {notice}");
                            this.panes
                                .collections
                                .update(cx, |panel, cx| panel.reload(Some(window), cx));
                            this.refresh_collection_scope(cx);
                            this.notice(&Notice::Done(notice.clone().into()), cx);
                        }
                        Err(error) => this.notice(
                            &Notice::Failed(
                                format!("Could not update from {file:?}: {error}").into(),
                            ),
                            cx,
                        ),
                    }
                })
                .ok();
        })
        .detach();
    }
}

#[cfg(test)]
mod tests {
    // Named imports rather than `super::*`: the parent module glob-imports
    // `gpui_kit::*`, and that macro set shadows `#[test]`.
    use restbook_core::Collection;

    use super::openapi;

    const SPEC: &str = r#"{
      "openapi": "3.1.0",
      "info": { "title": "Acme" },
      "servers": [{ "url": "https://api.acme.com/v1" }],
      "paths": {
        "/ping": { "get": { "summary": "Ping" } },
        "/things": { "post": { "summary": "Create", "requestBody": { "content": {
          "application/json": { "schema": { "type": "object", "required": ["name"],
            "properties": { "name": { "type": "string" } } } } } } } }
      }
    }"#;

    /// A real window, because `open_dialog` needs the component window state only
    /// `base::Root` installs, and because the review dialog reads the pending plan
    /// off the workspace inside its own update: a second borrow would panic.
    /// The header reads the ticks, and select-all moves every row: the dialog is
    /// a set of choices, not a yes/no.
    #[test]
    fn the_summary_counts_only_the_ticked_rows() {
        let plan = openapi::reimport(SPEC, &Collection::new("c", "C")).unwrap();
        let mut pending = super::PendingReimport::new("acme.json".to_owned(), plan);
        assert!(pending.all_selected());
        assert_eq!(pending.selected_count(), pending.total());

        pending.set_all(false);
        assert!(!pending.any_selected());
        assert_eq!(pending.summary(), "");

        pending.set(0, true);
        assert_eq!(pending.selected_count(), 1);
        assert_eq!(pending.summary(), "1 new operation");
    }

    #[gpui_kit::test]
    fn opening_the_review_dialog_does_not_reenter_the_workspace(cx: &mut gpui_kit::TestAppContext) {
        use gpui_kit::AppContext as _;

        cx.update(gpui_kit::init);
        crate::test_support::init_ui(cx);
        let _dir = crate::test_support::DataDir::new("reimport-dialog");

        let mut built = None;
        let (_root, cx) = cx.add_window_view(|window, cx| {
            let workspace = cx.new(|cx| super::Workspace::new(window, cx));
            built = Some(workspace.clone());
            gpui_kit::base::Root::new(workspace, window, cx)
        });
        let workspace = built.expect("the window built a workspace");

        let plan = super::openapi::reimport(SPEC, &Collection::new("c-1", "Acme")).unwrap();
        assert!(
            !plan.changes.is_empty(),
            "the fixture must change something"
        );

        cx.update(|window, cx| {
            window.refresh();
            window.draw(cx).clear(cx);
            workspace.update(cx, |workspace, cx| {
                workspace.reimport_pending =
                    Some(super::PendingReimport::new("acme.json".to_owned(), plan));
                workspace.open_reimport_dialog(window, cx);
            });
        });
        cx.run_until_parked();
    }
}
