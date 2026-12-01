//! The *Insert from a response…* picker.
//!
//! A `{{chain:<request>.<path>}}` reference is a plain string, so it can be
//! typed. This dialog is the mouse route: it lists the values that can be named
//! right now and writes the reference where the user is typing.
//!
//! Only a response already open in a tab is offered. Reading a stored response
//! per saved request would decrypt one body each and stall the dialog; a send
//! is what puts a response in memory, so that is the affordance the picker
//! points at.

use gpui_kit::component::button::*;
use gpui_kit::component::dialog::DialogFooter;
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::*;
use gpui_kit::*;

use crate::notice::Notice;
use crate::theme::{Metrics, Palette};

use crate::workspace::Workspace;

/// One pickable value: the reference as it will be written, and a sample of what
/// it resolves to today.
#[derive(Clone)]
pub(crate) struct ChainRow {
    pub reference: String,
    pub sample: String,
}

/// A sample is a hint, not the data: it is cut at a word-safe length so one long
/// token cannot widen the dialog.
fn sample(value: &str) -> String {
    const MAX_CHARS: usize = 40;

    let flat = value.split_whitespace().collect::<Vec<_>>().join(" ");
    match flat.char_indices().nth(MAX_CHARS) {
        Some((cut, _)) => format!("{}…", &flat[..cut]),
        None => flat,
    }
}

impl Workspace {
    /// The values a `{{chain:…}}` reference can name right now: every scalar
    /// leaf of a response open in a tab bound to a saved request.
    ///
    /// A request open twice lists once, so a reference never appears twice.
    fn chain_rows(&self, cx: &App) -> Vec<ChainRow> {
        let mut rows: Vec<ChainRow> = Vec::new();

        for tab in self.tabs.iter() {
            let Some(node) = tab.node.as_deref() else {
                continue;
            };
            let Some(document) = self.documents.get(&tab.id) else {
                continue;
            };
            let body = {
                let document = document.read(cx);
                let Some(response) = &document.response else {
                    continue;
                };
                response.body.as_bytes().to_vec()
            };
            let Some(name) = self.panes.collections.read(cx).saved_name(node) else {
                continue;
            };
            let Ok(paths) = restbook_core::chain::paths(&body) else {
                continue;
            };

            for path in paths {
                let reference = format!("{name}.{path}");
                if rows.iter().any(|row| row.reference == reference) {
                    continue;
                }
                let value = restbook_core::chain::value_at(&body, &path).unwrap_or_default();
                rows.push(ChainRow {
                    reference,
                    sample: sample(&value),
                });
            }
        }

        rows
    }

    /// Open the picker, or say why there is nothing to pick from.
    ///
    /// `Escape` and the footer's close both return focus to the trigger; picking
    /// a row returns it to the URL field, where the reference was written.
    pub(crate) fn open_chain_picker(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let rows = self.chain_rows(cx);
        if rows.is_empty() {
            self.notice(
                &Notice::Failed("No response to pick from. Send a saved request first.".into()),
                cx,
            );
            return;
        }
        self.chain_picker_rows = rows;

        let workspace = cx.entity();
        let metrics = Metrics::current(cx);
        let palette = Palette::new(cx);

        window.open_dialog(cx, move |dialog, _window, cx| {
            let rows = workspace.read(cx).chain_picker_rows.clone();

            let list =
                div()
                    .id("chain-picker-rows")
                    .max_h(px(320.))
                    .overflow_y_scrollbar()
                    .child(v_flex().gap(px(metrics.space_xs)).children(
                        rows.iter().enumerate().map(|(index, row)| {
                            let reference = row.reference.clone();
                            let sample = row.sample.clone();
                            Button::new(("chain-picker-row", index as u64))
                                .label(reference.clone())
                                .tooltip(sample)
                                .ghost()
                                .compact()
                                .w_full()
                                .on_click({
                                    let workspace = workspace.clone();
                                    move |_, window, cx| {
                                        // The braces the token is written with,
                                        // escaped for `format!`.
                                        let token = format!("{{{{chain:{reference}}}}}");
                                        workspace.update(cx, |this, cx| {
                                            let editor = this.panes.request.read(cx).editor();
                                            editor.update(cx, |editor, cx| {
                                                editor.insert_url(token.clone(), window, cx)
                                            });
                                        });
                                        window.close_dialog(cx);
                                    }
                                })
                        }),
                    ));

            let cancel = Button::new("chain-picker-close")
                .label("Close")
                .ghost()
                .on_click(|_, window, cx| window.close_dialog(cx));

            dialog
                .title("Insert from a response")
                .w_112()
                .child(
                    v_flex()
                        .gap(px(metrics.space_md))
                        .py(px(metrics.space_sm))
                        .child(
                            div()
                                .text_sm()
                                .text_color(palette.foreground)
                                .child("Writes a {{chain:…}} reference into the URL at the caret."),
                        )
                        .child(
                            div().text_xs().text_color(palette.muted).child(
                                "The request it names runs first when it has no response yet.",
                            ),
                        )
                        .child(list),
                )
                .footer(DialogFooter::new().child(cancel))
                .on_cancel(|_, window, cx| {
                    window.close_dialog(cx);
                    true
                })
        });
    }
}
