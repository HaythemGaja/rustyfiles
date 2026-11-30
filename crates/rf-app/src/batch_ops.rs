//! Batch operations dialog: copy / move / delete / ZIP a selection,
//! with a preview list and a confirm step for the destructive ones.
//!
//! Copy and Move go through the Status Center (its own progress and
//! conflict handling); Delete asks first and goes to the Recycle Bin;
//! ZIP runs on a background thread (`rf_archive::compress`, `Format::Zip`).
//! Snapshot entries never reach this dialog (the menu entry is guarded),
//! and any virtual (`snapshot://`) path is refused here as well.
//!
//! Embed: `cx.new(|cx| BatchOps::new(paths, cx))`, subscribe to
//! [`BatchOpsEvent::Close`]. The view renders only the card; the caller
//! positions it as an overlay.

use std::path::PathBuf;

use gpui_kit::assets::IconName as L;
use gpui_kit::component::{Icon, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use rf_win::fileops::Transfer;

use crate::t;
use crate::theme::{self, Palette};

pub enum BatchOpsEvent {
    Close,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Op {
    Copy,
    Move,
    Delete,
    Zip,
}

pub struct BatchOps {
    paths: Vec<PathBuf>,
    dir: PathBuf,
    sizes: Vec<Option<u64>>,
    op: Op,
    target: Option<PathBuf>,
    running: bool,
    error: Option<String>,
}

impl EventEmitter<BatchOpsEvent> for BatchOps {}

fn chip(id: impl Into<ElementId>, label: &'static str, on: bool, p: &Palette) -> Stateful<Div> {
    div()
        .id(id)
        .px_3()
        .py_1()
        .rounded(theme::RADIUS_SM)
        .text_sm()
        .cursor_pointer()
        .when(on, |d| d.bg(p.card_bg).text_color(p.text).shadow_sm())
        .when(!on, |d| d.text_color(p.text_secondary).hover(|s| s.text_color(p.text)))
        .child(label)
}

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

impl BatchOps {
    pub fn new(paths: Vec<PathBuf>, cx: &mut Context<Self>) -> Self {
        let dir = paths.first().and_then(|p| p.parent().map(|d| d.to_path_buf())).unwrap_or_default();
        // Refuse virtual (snapshot://) paths outright — they are history, not files.
        let paths: Vec<PathBuf> = paths.into_iter().filter(|p| !rf_core::snapshot::is_virtual_path(p)).collect();
        let paths2 = paths.clone();
        let stat = cx.background_spawn(async move {
            paths2
                .iter()
                .map(|p| std::fs::metadata(p).ok().filter(|m| m.is_file()).map(|m| m.len()))
                .collect::<Vec<_>>()
        });
        cx.spawn(async move |this, cx| {
            let sizes = stat.await;
            let _ = this.update(cx, |b, cx| {
                b.sizes = sizes;
                cx.notify();
            });
        })
        .detach();
        Self { paths, dir, sizes: Vec::new(), op: Op::Copy, target: None, running: false, error: None }
    }

    fn can_apply(&self) -> bool {
        if self.running || self.paths.is_empty() {
            return false;
        }
        match self.op {
            Op::Copy | Op::Move => self.target.is_some(),
            Op::Delete | Op::Zip => true,
        }
    }

    fn zip_dest(&self) -> PathBuf {
        let stem = if self.paths.len() == 1 {
            self.paths[0].file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_else(|| "arsiv".to_string())
        } else {
            "secilen-ogeler".to_string()
        };
        let mut dest = self.dir.join(format!("{stem}.zip"));
        let mut i = 2;
        while dest.exists() {
            dest = self.dir.join(format!("{stem} ({i}).zip"));
            i += 1;
        }
        dest
    }

    fn pick_target(&mut self, cx: &mut Context<Self>) {
        let (tx, rx) = std::sync::mpsc::sync_channel::<Option<PathBuf>>(1);
        let title = t!("Hedef klasörü seçin").to_string();
        rf_win::sta::run(move |owner| {
            let _ = tx.send(rf_win::dialogs::pick(owner, &title, rf_win::dialogs::Pick::Folder).ok().flatten());
        });
        cx.spawn(async move |this, cx| {
            let picked = cx.background_executor().spawn(async move { rx.recv().ok().flatten() }).await;
            if let Some(dir) = picked {
                let _ = this.update(cx, |b, cx| {
                    b.target = Some(dir);
                    cx.notify();
                });
            }
        })
        .detach();
    }

    fn apply(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.can_apply() {
            return;
        }
        match self.op {
            Op::Delete => {
                let paths = self.paths.clone();
                let n = paths.len();
                let ask = crate::prompt::ask(
                    t!("Seçilen öğeler silinsin mi?"),
                    format!("{} {}", crate::i18n::items(n), t!("geri dönüşüm kutusuna taşınacak.")),
                    window,
                    cx,
                );
                self.running = true;
                cx.notify();
                cx.spawn(async move |this, cx| {
                    let yes = ask.await.unwrap_or(false);
                    if yes {
                        let _ = cx.update(|cx| crate::status_center::delete(cx, paths, false));
                        let _ = this.update(cx, |_, cx| cx.emit(BatchOpsEvent::Close));
                    } else {
                        let _ = this.update(cx, |b, cx| {
                            b.running = false;
                            cx.notify();
                        });
                    }
                })
                .detach();
            }
            Op::Copy | Op::Move => {
                let kind = if self.op == Op::Copy { Transfer::Copy } else { Transfer::Move };
                let dest = self.target.clone().unwrap_or_default();
                let paths = self.paths.clone();
                // Status Center owns progress + conflict handling; the dialog closes now.
                crate::status_center::transfer(cx, kind, paths, dest);
                cx.emit(BatchOpsEvent::Close);
            }
            Op::Zip => {
                let sources = self.paths.clone();
                let dest = self.zip_dest();
                self.running = true;
                cx.notify();
                let work = cx.background_spawn(async move {
                    rf_archive::compress(&sources, &dest, rf_archive::Format::Zip, 6, &mut |_| {}, &|| false)
                        .map_err(|e| e.to_string())
                });
                cx.spawn(async move |this, cx| {
                    let r = work.await;
                    let _ = this.update(cx, |b, cx| match r {
                        Ok(_) => cx.emit(BatchOpsEvent::Close),
                        Err(e) => {
                            b.running = false;
                            b.error = Some(e);
                            cx.notify();
                        }
                    });
                })
                .detach();
            }
        }
    }
}

impl Render for BatchOps {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = Palette::for_window(window);
        let total: u64 = self.sizes.iter().flatten().sum();
        let header = h_flex()
            .px_4()
            .py_3()
            .gap_2()
            .items_center()
            .border_b_1()
            .border_color(p.divider)
            .child(Icon::new(L::Layers).size(px(18.)).text_color(p.text_secondary))
            .child(
                v_flex()
                    .flex_1()
                    .child(div().text_sm().font_weight(FontWeight::SEMIBOLD).child(t!("Toplu işlemler")))
                    .child(
                        div()
                            .text_xs()
                            .text_color(p.text_secondary)
                            .child(format!("{} · {}", crate::i18n::items(self.paths.len()), rf_core::format::size(total))),
                    ),
            )
            .child(
                div()
                    .id("bo-close")
                    .size(px(28.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(theme::RADIUS_SM)
                    .cursor_pointer()
                    .hover(|s| s.bg(p.hover))
                    .child(Icon::new(L::X).size(px(14.)))
                    .on_click(cx.listener(|_, _, _, cx| cx.emit(BatchOpsEvent::Close))),
            );

        let tabs = [(Op::Copy, t!("Kopyala")), (Op::Move, t!("Taşı")), (Op::Delete, t!("Sil")), (Op::Zip, t!("ZIP oluştur"))];
        let mut seg = h_flex().p_0p5().gap_0p5().rounded(theme::RADIUS).bg(p.hover);
        for (i, (op, label)) in tabs.into_iter().enumerate() {
            seg = seg.child(chip(("bo-tab", i), label, self.op == op, &p).on_click(cx.listener(move |this, _, _, cx| {
                this.op = op;
                cx.notify();
            })));
        }
        let top = v_flex().px_4().py_3().gap_2().child(seg).child(match self.op {
            Op::Copy | Op::Move => {
                let label = self.target.as_ref().map(|d| d.display().to_string()).unwrap_or_else(|| t!("Hedef klasör seçilmedi").to_string());
                h_flex()
                    .gap_2()
                    .items_center()
                    .child(button("bo-target", t!("Hedef klasör seç…"), false, true, &p).on_click(cx.listener(|this, _, _, cx| this.pick_target(cx))))
                    .child(div().flex_1().min_w_0().overflow_hidden().text_ellipsis().whitespace_nowrap().text_sm().text_color(p.text_secondary).child(label))
                    .into_any_element()
            }
            Op::Zip => div()
                .text_sm()
                .text_color(p.text_secondary)
                .child(format!("{} {}", t!("Arşiv:"), self.zip_dest().display()))
                .into_any_element(),
            Op::Delete => div().text_sm().text_color(p.danger).child(t!("Seçilen öğeler geri dönüşüm kutusuna taşınacak.")).into_any_element(),
        });

        let n = self.paths.len();
        let list = uniform_list(
            "bo-rows",
            n,
            cx.processor(move |this, range: std::ops::Range<usize>, window, _cx| {
                let p = Palette::for_window(window);
                range
                    .map(|i| {
                        let path = &this.paths[i];
                        let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                        let parent = path.parent().map(|d| d.to_string_lossy().into_owned()).unwrap_or_default();
                        let size = this.sizes.get(i).and_then(|s| *s).map(rf_core::format::size).unwrap_or_default();
                        h_flex()
                            .id(("bo-row", i))
                            .w_full()
                            .h(px(28.))
                            .px_3()
                            .gap_2()
                            .items_center()
                            .rounded(theme::RADIUS_SM)
                            .text_sm()
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .overflow_hidden()
                                    .text_ellipsis()
                                    .whitespace_nowrap()
                                    .child(name),
                            )
                            .child(div().text_xs().text_color(p.text_secondary).child(size))
                            .child(
                                div()
                                    .min_w_0()
                                    .overflow_hidden()
                                    .text_ellipsis()
                                    .whitespace_nowrap()
                                    .text_xs()
                                    .text_color(p.text_tertiary)
                                    .child(parent),
                            )
                            .into_any_element()
                    })
                    .collect::<Vec<_>>()
            }),
        )
        .flex_1()
        .p_1p5();

        let status = match &self.error {
            Some(e) => crate::i18n::td(e),
            None => match self.op {
                Op::Copy => t!("Seçilen öğeler hedef klasöre kopyalanacak.").to_string(),
                Op::Move => t!("Seçilen öğeler hedef klasöre taşınacak.").to_string(),
                Op::Delete => t!("Silme işlemi geri dönüşüm kutusuna taşır.").to_string(),
                Op::Zip => t!("Seçilen öğeler tek bir ZIP arşivine sıkıştırılacak.").to_string(),
            },
        };
        let footer = h_flex()
            .px_4()
            .py_3()
            .gap_2()
            .items_center()
            .border_t_1()
            .border_color(p.divider)
            .child(div().flex_1().text_sm().text_color(if self.error.is_some() { p.danger } else { p.text_secondary }).child(status))
            .child(button("bo-cancel", t!("İptal"), false, true, &p).on_click(cx.listener(|_, _, _, cx| cx.emit(BatchOpsEvent::Close))))
            .child(button("bo-apply", t!("Uygula"), true, self.can_apply(), &p).on_click(cx.listener(|this, _, window, cx| this.apply(window, cx))));

        v_flex()
            .w(px(720.))
            .h(px(520.))
            .rounded(px(12.))
            .overflow_hidden()
            .bg(p.card_bg)
            .border_1()
            .border_color(p.border)
            .shadow_lg()
            .text_color(p.text)
            .child(header)
            .child(top)
            .child(list)
            .child(footer)
    }
}
