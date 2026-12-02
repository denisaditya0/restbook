//! Re-import a document over the collection it already made: compare off the UI
//! thread, show what would change, and write nothing until the user agrees.
//!
//! The engine half is `core::import::openapi::reimport`; this module is the seam
//! that decides when it applies and the dialog that reviews its answer.

use std::rc::Rc;
use std::sync::Arc;

use gpui_kit::component::button::*;
use gpui_kit::component::dialog::DialogFooter;
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::{v_flex, WindowExt as _};
use gpui_kit::*;

use restbook_core::import::openapi::{self, ChangeKind, Filled, Reimport};
use restbook_core::Store;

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
}

impl PendingReimport {
    /// The line above the rows.
    fn summary(&self) -> String {
        summary_of(&self.plan)
    }

    /// One row per touched operation: the method, the path it answers, and the
    /// request's own name, so a reviewer knows which request moves.
    fn rows(&self) -> Vec<String> {
        self.plan
            .changes
            .iter()
            .map(|change| {
                let what = match &change.kind {
                    ChangeKind::Added => "new".to_owned(),
                    ChangeKind::Updated(parts) => format!("filled in {}", parts_of(parts)),
                };
                format!(
                    "{} {} · {} — {what}",
                    change.method.as_str(),
                    change.path,
                    change.name
                )
            })
            .collect()
    }
}

/// Write the merged collection. The one store write a re-import makes.
pub(super) fn save_plan(store: &dyn Store, plan: &Reimport) -> Result<(), String> {
    store
        .save_collection(&plan.collection)
        .map_err(|error| error.to_string())
}

/// What applying `plan` does, in the words the dialog and the notice share.
fn summary_of(plan: &Reimport) -> String {
    let added = plan
        .changes
        .iter()
        .filter(|change| change.kind == ChangeKind::Added)
        .count();
    let filled = plan.changes.len() - added;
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

/// The change rows, capped the way the import report is, because a document can
/// name thousands of operations and one line each will not do.
fn changes_list(rows: &[String], palette: &Palette, metrics: Metrics) -> AnyElement {
    let mut list = v_flex().gap(px(metrics.space_xs));
    for row in rows.iter().take(REPORT_ROW_LIMIT) {
        list = list.child(div().text_sm().child(row.clone()));
    }
    if rows.len() > REPORT_ROW_LIMIT {
        list = list.child(
            div()
                .text_sm()
                .text_color(palette.muted)
                .child(format!("and {} more", rows.len() - REPORT_ROW_LIMIT)),
        );
    }
    div()
        .max_h(px(metrics.row_height * 10.))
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
        self.reimport_pending = Some(PendingReimport { file, plan });
        self.open_reimport_dialog(window, cx);
    }

    /// Show what applying the document changes, and write nothing until the user
    /// says so. The rows are the change set the engine returned; the store write
    /// happens on the confirm, in [`Self::apply_reimport`].
    pub(crate) fn open_reimport_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(pending) = self.reimport_pending.as_ref() else {
            return;
        };
        let title = format!("Update {:?}?", pending.plan.collection.name);
        let summary = pending.summary();
        let source = format!(
            "From {:?}. Only missing rows and bodies are added; nothing is overwritten.",
            pending.file
        );
        let rows = pending.rows();

        let workspace = cx.entity();
        let palette = Palette::new(cx);
        let metrics = Metrics::current(cx);

        // The footer button and Enter read the pending plan at the click, not
        // when the dialog was built.
        type Confirm = Rc<dyn Fn(&mut Window, &mut App) -> bool>;
        let confirm_workspace = workspace.clone();
        let confirm: Confirm = Rc::new(move |window, cx| {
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

        window.open_dialog(cx, move |dialog, _window, _cx| {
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
                .on_click({
                    let confirm = for_button.clone();
                    move |_, window, cx| {
                        if confirm(window, cx) {
                            window.close_dialog(cx);
                        }
                    }
                });

            dialog
                .title(title.clone())
                .w_112()
                .child(
                    v_flex()
                        .gap(px(metrics.space_sm))
                        .py(px(metrics.space_sm))
                        .child(
                            div()
                                .text_sm()
                                .text_color(palette.muted)
                                .child(summary.clone()),
                        )
                        .child(
                            div()
                                .text_xs()
                                .text_color(palette.muted)
                                .child(source.clone()),
                        )
                        .child(changes_list(&rows, &palette, metrics)),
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
        let PendingReimport { file, plan } = pending;
        let notice = format!("Updated {:?}: {}", plan.collection.name, summary_of(&plan));
        self.show_import_busy("Updating", &file, "Saving", None, window, cx);
        let store = self.store.clone();
        cx.spawn_in(window, async move |workspace, cx| {
            let saved = cx
                .background_spawn(async move { save_plan(store.as_ref(), &plan) })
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
                workspace.reimport_pending = Some(super::PendingReimport {
                    file: "acme.json".to_owned(),
                    plan,
                });
                workspace.open_reimport_dialog(window, cx);
            });
        });
        cx.run_until_parked();
    }
}
