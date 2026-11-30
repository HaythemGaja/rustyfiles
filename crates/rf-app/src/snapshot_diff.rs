//! Snapshot diff view: what changed between two snapshots of one folder,
//! in three groups (added / removed / changed). Read-only.
//!
//! Embed: `cx.new(|cx| SnapshotDiffView::new(old_name, new_name, diff, cx))`,
//! subscribe to [`SnapshotDiffEvent::Close`]. The view renders only the
//! card; the caller positions it as an overlay.

use std::path::PathBuf;

use gpui_kit::assets::IconName as L;
use gpui_kit::component::{Icon, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use rf_core::snapshot::SnapshotDiff;
use rf_core::Entry;

use crate::t;
use crate::theme::{self, Palette};

pub enum SnapshotDiffEvent {
    Close,
}

enum Row {
    Section { label: String, count: usize, icon: L },
    Added { path: PathBuf, entry: Entry },
    Removed { path: PathBuf, entry: Entry },
    Changed { path: PathBuf, old: Entry, new: Entry },
}

pub struct SnapshotDiffView {
    old_name: String,
    new_name: String,
    diff: SnapshotDiff,
    rows: Vec<Row>,
}

impl EventEmitter<SnapshotDiffEvent> for SnapshotDiffView {}

fn button(id: &'static str, label: &'static str, primary: bool, enabled: bool, p: &Palette) -> Stateful<Div> {
    div()
        .id(id)
        .h(px(32.))
        .px_4()
        .flex()
        .items_center()
        .justify_center()
        .rounded(theme::RADIUS_SM)
        .text_sm()
        .when(primary, |d| d.bg(p.accent).text_color(p.accent_text))
        .when(!primary, |d| d.bg(p.hover))
        .when(enabled, |d| d.cursor_pointer().hover(|s| s.opacity(0.85)))
        .when(!enabled, |d| d.opacity(0.45))
        .child(label)
}

impl SnapshotDiffView {
    pub fn new(old_name: String, new_name: String, diff: SnapshotDiff, _cx: &mut Context<Self>) -> Self {
        let mut rows = Vec::new();
        if !diff.added.is_empty() {
            rows.push(Row::Section { label: t!("Eklenen").to_string(), count: diff.added.len(), icon: L::Plus });
            for (p, e) in &diff.added {
                rows.push(Row::Added { path: p.clone(), entry: e.clone() });
            }
        }
        if !diff.removed.is_empty() {
            rows.push(Row::Section { label: t!("Silinen").to_string(), count: diff.removed.len(), icon: L::Minus });
            for (p, e) in &diff.removed {
                rows.push(Row::Removed { path: p.clone(), entry: e.clone() });
            }
        }
        if !diff.changed.is_empty() {
            rows.push(Row::Section { label: t!("Değişen").to_string(), count: diff.changed.len(), icon: L::Pencil });
            for (p, o, n) in &diff.changed {
                rows.push(Row::Changed { path: p.clone(), old: o.clone(), new: n.clone() });
            }
        }
        Self { old_name, new_name, diff, rows }
    }
}

impl Render for SnapshotDiffView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = Palette::for_window(window);
        let header = h_flex()
            .px_4()
            .py_3()
            .gap_2()
            .items_center()
            .border_b_1()
            .border_color(p.divider)
            .child(Icon::new(L::GitCompareArrows).size(px(18.)).text_color(p.text_secondary))
            .child(
                v_flex()
                    .flex_1()
                    .child(div().text_sm().font_weight(FontWeight::SEMIBOLD).child(t!("Anlık görüntü karşılaştırması")))
                    .child(
                        div()
                            .text_xs()
                            .text_color(p.text_secondary)
                            .child(format!("{} → {}", self.old_name, self.new_name)),
                    ),
            )
            .child(
                div()
                    .id("sd-close")
                    .size(px(28.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(theme::RADIUS_SM)
                    .cursor_pointer()
                    .hover(|s| s.bg(p.hover))
                    .child(Icon::new(L::X).size(px(14.)))
                    .on_click(cx.listener(|_, _, _, cx| cx.emit(SnapshotDiffEvent::Close))),
            );

        let n = self.rows.len();
        let list = if n == 0 {
            div()
                .flex_1()
                .flex()
                .items_center()
                .justify_center()
                .text_color(p.text_secondary)
                .child(t!("İki anlık görüntü arasında fark yok").to_string())
                .into_any_element()
        } else {
            uniform_list(
                "sd-rows",
                n,
                cx.processor(move |this, range: std::ops::Range<usize>, window, _cx| {
                    let p = Palette::for_window(window);
                    range
                        .map(|i| match &this.rows[i] {
                            Row::Section { label, count, icon } => h_flex()
                                .id(("sd-section", i))
                                .w_full()
                                .h(px(30.))
                                .px_3()
                                .gap_2()
                                .items_center()
                                .bg(p.tile_bg)
                                .text_sm()
                                .font_weight(FontWeight::SEMIBOLD)
                                .child(Icon::new(*icon).size(px(14.)).text_color(p.text_secondary))
                                .child(div().child(label.clone()))
                                .child(div().text_color(p.text_secondary).child(count.to_string()))
                                .into_any_element(),
                            Row::Added { path, entry } => file_row(i, path, &entry.name, &format_size(entry.size), L::Plus, p.accent, &p),
                            Row::Removed { path, entry } => file_row(i, path, &entry.name, &format_size(entry.size), L::Minus, p.danger, &p),
                            Row::Changed { path, old, new } => {
                                let detail = if old.size != new.size {
                                    format!("{} → {}", format_size(old.size), format_size(new.size))
                                } else {
                                    t!("değişti").to_string()
                                };
                                file_row(i, path, &old.name, &detail, L::Pencil, p.text_secondary, &p)
                            }
                        })
                        .collect::<Vec<_>>()
                }),
            )
            .flex_1()
            .p_1p5()
            .into_any_element()
        };

        let footer = h_flex()
            .px_4()
            .py_3()
            .gap_2()
            .items_center()
            .border_t_1()
            .border_color(p.divider)
            .child(
                div().flex_1().text_sm().text_color(p.text_secondary).child(format!(
                    "{} {} · {} {} · {} {}",
                    self.diff.added.len(),
                    t!("eklenen"),
                    self.diff.removed.len(),
                    t!("silinen"),
                    self.diff.changed.len(),
                    t!("değişen")
                )),
            )
            .child(button("sd-close-btn", t!("Kapat"), true, true, &p).on_click(cx.listener(|_, _, _, cx| cx.emit(SnapshotDiffEvent::Close))));

        v_flex()
            .w(px(720.))
            .h(px(560.))
            .rounded(px(12.))
            .overflow_hidden()
            .bg(p.card_bg)
            .border_1()
            .border_color(p.border)
            .shadow_lg()
            .text_color(p.text)
            .child(header)
            .child(list)
            .child(footer)
    }
}

fn format_size(b: u64) -> String {
    rf_core::format::size(b)
}

fn file_row(i: usize, path: &PathBuf, name: &str, detail: &str, icon: L, color: Hsla, p: &Palette) -> AnyElement {
    let parent = path.parent().map(|d| d.to_string_lossy().into_owned()).unwrap_or_default();
    h_flex()
        .id(("sd-file", i))
        .w_full()
        .h(px(28.))
        .px_3()
        .gap_2()
        .items_center()
        .rounded(theme::RADIUS_SM)
        .text_sm()
        .child(Icon::new(icon).size(px(13.)).text_color(color))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .overflow_hidden()
                .text_ellipsis()
                .whitespace_nowrap()
                .child(name.to_string()),
        )
        .child(
            div()
                .min_w_0()
                .overflow_hidden()
                .text_ellipsis()
                .whitespace_nowrap()
                .text_xs()
                .text_color(p.text_tertiary)
                .child(format!("{detail} · {parent}")),
        )
        .into_any_element()
}
