//! Duplicate finder dialog: groups of identical files under a folder,
//! one kept per group by default, the rest deleted only after a confirm.
//!
//! The scan runs on a background thread (`rf_win::walkfiles` collects,
//! `rf_core::duplicates` groups by size → first-chunk hash → full
//! SHA-256). Nothing is deleted silently: the user checks the files and
//! confirms, and the deletion goes to the Recycle Bin.
//!
//! Embed: `cx.new(|cx| DupFinder::new(root, cx))`, subscribe to
//! [`DupFinderEvent::Close`]. The view renders only the card; the caller
//! positions it as an overlay (see `Workspace::open_dup_finder`).

use std::collections::HashSet;
use std::path::PathBuf;

use gpui_kit::assets::IconName as L;
use gpui_kit::component::{Icon, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use rf_core::duplicates::DuplicateGroup;

use crate::t;
use crate::theme::{self, Palette};

pub enum DupFinderEvent {
    Close,
}

enum State {
    Scanning,
    Done { groups: Vec<DuplicateGroup>, skipped: usize },
}

enum Row {
    Group { count: usize, size: u64, hash: String },
    File { path: PathBuf },
}

pub struct DupFinder {
    root: PathBuf,
    state: State,
    rows: Vec<Row>,
    /// Files marked for deletion. Default: every file except the first of each group.
    checked: HashSet<PathBuf>,
    deleting: bool,
    result: Option<String>,
}

impl EventEmitter<DupFinderEvent> for DupFinder {}

fn checkbox(id: impl Into<ElementId>, on: bool, p: &Palette) -> Stateful<Div> {
    div()
        .id(id)
        .size(px(16.))
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(4.))
        .border_1()
        .border_color(if on { p.accent } else { p.text_tertiary })
        .when(on, |d| d.bg(p.accent))
        .when(on, |d| d.child(Icon::new(L::Check).size(px(12.)).text_color(p.accent_text)))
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

impl DupFinder {
    pub fn new(root: PathBuf, cx: &mut Context<Self>) -> Self {
        let root2 = root.clone();
        let scan = cx.background_spawn(async move {
            let cancel = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
            let (files, skipped) = rf_win::walkfiles::collect_all(&root2, &|| cancel.load(std::sync::atomic::Ordering::Relaxed));
            let groups = rf_core::duplicates::find_duplicates(&files);
            (groups, skipped)
        });
        cx.spawn(async move |this, cx| {
            let (groups, skipped) = scan.await;
            let _ = this.update(cx, |d, cx| {
                d.state = State::Done { groups, skipped };
                d.rebuild_rows();
                cx.notify();
            });
        })
        .detach();
        Self { root, state: State::Scanning, rows: Vec::new(), checked: HashSet::new(), deleting: false, result: None }
    }

    /// Flatten the groups into list rows, and check every file except the
    /// first of each group (keep one per group).
    fn rebuild_rows(&mut self) {
        self.rows.clear();
        self.checked.clear();
        if let State::Done { groups, .. } = &self.state {
            for g in groups.iter() {
                self.rows.push(Row::Group { count: g.files.len(), size: g.size, hash: g.sha256.clone() });
                for (i, f) in g.files.iter().enumerate() {
                    if i > 0 {
                        self.checked.insert(f.clone());
                    }
                    self.rows.push(Row::File { path: f.clone() });
                }
            }
        }
    }

    fn toggle(&mut self, path: &PathBuf, cx: &mut Context<Self>) {
        if !self.checked.remove(path) {
            self.checked.insert(path.clone());
        }
        cx.notify();
    }

    fn delete_checked(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.checked.is_empty() || self.deleting {
            return;
        }
        let paths: Vec<PathBuf> = self.checked.iter().cloned().collect();
        let n = paths.len();
        let ask = crate::prompt::ask(
            t!("Seçilen yinelenenler silinsin mi?"),
            format!("{} {}", crate::i18n::items(n), t!("geri dönüşüm kutusuna taşınacak.")),
            window,
            cx,
        );
        self.deleting = true;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let yes = ask.await.unwrap_or(false);
            if !yes {
                let _ = this.update(cx, |d, cx| {
                    d.deleting = false;
                    cx.notify();
                });
                return;
            }
            let _ = cx.update(|cx| crate::status_center::delete(cx, paths.clone(), false));
            let _ = this.update(cx, |d, cx| d.finish_delete(&paths, n, cx));
        })
        .detach();
    }

    /// After a confirmed delete: the deleted files leave their groups,
    /// empty groups leave the list, and the result line says what went
    /// to the Recycle Bin.
    fn finish_delete(&mut self, paths: &[PathBuf], n: usize, cx: &mut Context<Self>) {
        self.deleting = false;
        if let State::Done { groups, .. } = &mut self.state {
            let gone: HashSet<&PathBuf> = paths.iter().collect();
            for g in groups.iter_mut() {
                g.files.retain(|f| !gone.contains(f));
            }
            groups.retain(|g| g.files.len() > 1);
        }
        self.result = Some(format!("{} {}", crate::i18n::items(n), t!("silindi (geri dönüşüm kutusunda)")));
        self.rebuild_rows();
        cx.notify();
    }

    /// "Keep newest, delete the rest": in every group the copy with the
    /// newest modification time stays, the rest go to the Recycle Bin —
    /// after a confirm that lists what will be deleted (first 10 + count).
    fn delete_keep_newest(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.deleting {
            return;
        }
        let groups = match &self.state {
            State::Done { groups, .. } => groups.clone(),
            _ => return,
        };
        let mtime = |p: &PathBuf| std::fs::metadata(p).and_then(|m| m.modified()).unwrap_or(std::time::SystemTime::UNIX_EPOCH);
        let mut victims: Vec<PathBuf> = Vec::new();
        for g in &groups {
            if g.files.len() < 2 {
                continue;
            }
            // Newest wins; on a tie the later-listed copy wins (the
            // groups' files are sorted by path, so this is stable).
            let newest = g.files.iter().max_by_key(|p| mtime(p)).unwrap();
            for f in &g.files {
                if f != newest {
                    victims.push(f.clone());
                }
            }
        }
        if victims.is_empty() {
            return;
        }
        let mut msg = format!("{} {}", crate::i18n::items(victims.len()), t!("geri dönüşüm kutusuna taşınacak."));
        msg.push_str("\n\n");
        for v in victims.iter().take(10) {
            msg.push_str(&format!("• {}\n", v.display()));
        }
        if victims.len() > 10 {
            msg.push_str(&format!("… +{} {}", victims.len() - 10, t!("öğe daha")));
        }
        let ask = crate::prompt::ask(t!("Yalnızca en yeni kopya kalsın mı?"), msg, window, cx);
        self.deleting = true;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let yes = ask.await.unwrap_or(false);
            if !yes {
                let _ = this.update(cx, |d, cx| {
                    d.deleting = false;
                    cx.notify();
                });
                return;
            }
            let n = victims.len();
            let _ = cx.update(|cx| crate::status_center::delete(cx, victims.clone(), false));
            let _ = this.update(cx, |d, cx| d.finish_delete(&victims, n, cx));
        })
        .detach();
    }

    fn reclaimable(&self) -> u64 {
        match &self.state {
            State::Done { groups, .. } => groups.iter().map(|g| g.size * (g.files.len() - 1) as u64).sum(),
            _ => 0,
        }
    }
}

impl Render for DupFinder {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = Palette::for_window(window);
        let status = match &self.state {
            State::Scanning => t!("Taranıyor…").to_string(),
            State::Done { groups, skipped } => {
                let mut s = format!(
                    "{} {}, {}",
                    groups.len(),
                    t!("yinelenen grup"),
                    format!("{} {}", rf_core::format::size(self.reclaimable()), t!("kazanılabilir"))
                );
                if *skipped > 0 {
                    s.push_str(&format!(" ({} {})", skipped, t!("klasör okunamadı")));
                }
                s
            }
        };
        let header = h_flex()
            .px_4()
            .py_3()
            .gap_2()
            .items_center()
            .border_b_1()
            .border_color(p.divider)
            .child(Icon::new(L::Files).size(px(18.)).text_color(p.text_secondary))
            .child(
                v_flex()
                    .flex_1()
                    .child(div().text_sm().font_weight(FontWeight::SEMIBOLD).child(t!("Yinelenenleri bul")))
                    .child(div().text_xs().text_color(p.text_secondary).child(self.root.display().to_string())),
            )
            .child(
                div()
                    .id("df-close")
                    .size(px(28.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(theme::RADIUS_SM)
                    .cursor_pointer()
                    .hover(|s| s.bg(p.hover))
                    .child(Icon::new(L::X).size(px(14.)))
                    .on_click(cx.listener(|_, _, _, cx| cx.emit(DupFinderEvent::Close))),
            );

        let n = self.rows.len();
        let list = if matches!(self.state, State::Scanning) {
            div().flex_1().flex().items_center().justify_center().text_color(p.text_secondary).child(t!("Taranıyor…")).into_any_element()
        } else if n == 0 {
            div()
                .flex_1()
                .flex()
                .items_center()
                .justify_center()
                .text_color(p.text_secondary)
                .child(t!("Yinelenen bulunamadı").to_string())
                .into_any_element()
        } else {
            uniform_list(
                "df-rows",
                n,
                cx.processor(move |this, range: std::ops::Range<usize>, window, cx| {
                    let p = Palette::for_window(window);
                    range
                        .map(|i| match &this.rows[i] {
                            Row::Group { count, size, hash, .. } => h_flex()
                                .id(("df-group", i))
                                .w_full()
                                .h(px(30.))
                                .px_3()
                                .gap_2()
                                .items_center()
                                .bg(p.tile_bg)
                                .text_sm()
                                .font_weight(FontWeight::SEMIBOLD)
                                .child(div().child(format!("{count} {}", t!("dosya"))))
                                .child(div().text_color(p.text_secondary).child(rf_core::format::size(*size)))
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .overflow_hidden()
                                        .text_ellipsis()
                                        .whitespace_nowrap()
                                        .text_xs()
                                        .text_color(p.text_tertiary)
                                        .child(format!("SHA-256 {}", &hash[..16.min(hash.len())])),
                                )
                                .into_any_element(),
                            Row::File { path } => {
                                let on = this.checked.contains(path);
                                let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                                let parent = path.parent().map(|d| d.to_string_lossy().into_owned()).unwrap_or_default();
                                let path2 = path.clone();
                                h_flex()
                                    .id(("df-file", i))
                                    .w_full()
                                    .h(px(28.))
                                    .px_3()
                                    .gap_2()
                                    .items_center()
                                    .rounded(theme::RADIUS_SM)
                                    .text_sm()
                                    .child(
                                        checkbox(("df-check", i), on, &p).on_click(cx.listener(move |this, _, _, cx| {
                                            this.toggle(&path2, cx)
                                        })),
                                    )
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .overflow_hidden()
                                            .text_ellipsis()
                                            .whitespace_nowrap()
                                            .child(name),
                                    )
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
                            }
                        })
                        .collect::<Vec<_>>()
                }),
            )
            .flex_1()
            .p_1p5()
            .into_any_element()
        };

        let can_keep_newest = matches!(&self.state, State::Done { groups, .. } if groups.iter().any(|g| g.files.len() > 1));
        let footer = h_flex()
            .px_4()
            .py_3()
            .gap_2()
            .items_center()
            .border_t_1()
            .border_color(p.divider)
            .child(div().flex_1().text_sm().text_color(p.text_secondary).child(self.result.clone().unwrap_or(status)))
            .child(button("df-cancel", t!("Kapat"), false, true, &p).on_click(cx.listener(|_, _, _, cx| cx.emit(DupFinderEvent::Close))))
            .child(
                button("df-delete", t!("Seçilenleri sil"), true, !self.checked.is_empty() && !self.deleting, &p)
                    .on_click(cx.listener(|this, _, window, cx| this.delete_checked(window, cx))),
            )
            .child(
                button("df-keep-newest", t!("En yenisini tut, gerisini sil"), false, can_keep_newest && !self.deleting, &p)
                    .on_click(cx.listener(|this, _, window, cx| this.delete_keep_newest(window, cx))),
            );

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
