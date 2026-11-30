//! Search across all remembered snapshots: one query checks every
//! `Snapshot_*.json` the app remembers (Settings' `snapshot_links`),
//! so a deleted file can be found without opening each snapshot.
//! Each hit shows which snapshot it came from; opening a hit browses
//! that snapshot (linked to its folder when the folder is still there).
//!
//! Embed: `cx.new(|cx| SnapshotSearch::new(links, window, cx))`,
//! subscribe to [`SnapshotSearchEvent`]. The view renders only the
//! card; the caller positions it as an overlay (see
//! `Workspace::open_snapshot_search`, like the duplicate finder).

use std::path::PathBuf;
use std::sync::Arc;

use gpui_kit::assets::IconName as L;
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::{Icon, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use rf_core::snapshot::{SnapshotLink, SnapshotProvider};

use crate::t;
use crate::theme::{self, Palette};

pub enum SnapshotSearchEvent {
    Close,
    OpenSnapshot { file: PathBuf, root: Option<PathBuf> },
}

impl EventEmitter<SnapshotSearchEvent> for SnapshotSearch {}

/// One hit: which snapshot it came from, and where the entry was.
struct Hit {
    snap_name: String,
    file: PathBuf,
    root: Option<PathBuf>,
    rel: String,
    name: String,
    size: u64,
    is_dir: bool,
}

/// Hits shown at most (the search itself still scans everything).
const MAX_HITS: usize = 200;

pub struct SnapshotSearch {
    query: Entity<InputState>,
    providers: Vec<(SnapshotLink, Arc<SnapshotProvider>)>,
    loading: bool,
    no_links: bool,
    hits: Vec<Hit>,
    selected: Option<usize>,
    _query_sub: Option<Subscription>,
}

impl SnapshotSearch {
    pub fn new(links: Vec<SnapshotLink>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let live: Vec<SnapshotLink> = links.into_iter().filter(|l| l.file.is_file()).collect();
        let no_links = live.is_empty();
        let query = cx.new(|cx| InputState::new(window, cx).placeholder(t!("Anlık görüntülerde ara…")));
        let sub = cx.subscribe_in(&query, window, |this, _, ev: &InputEvent, _, cx| {
            if matches!(ev, InputEvent::Change) {
                this.run_search(cx);
            }
        });
        query.update(cx, |s, cx| s.focus(window, cx));
        // Parse every remembered snapshot off the UI thread; the search
        // itself then runs over the in-memory providers.
        let load = cx.background_spawn(async move {
            let mut out = Vec::new();
            for link in live {
                let root = link.folder.is_dir().then(|| link.folder.clone());
                let parsed = std::fs::read_to_string(&link.file)
                    .ok()
                    .and_then(|text| SnapshotProvider::from_json(&text, root.as_deref()).ok());
                if let Some(p) = parsed {
                    out.push((link, Arc::new(p)));
                }
            }
            out
        });
        cx.spawn(async move |this, cx| {
            let providers = load.await;
            let _ = this.update(cx, |s, cx| {
                s.providers = providers;
                s.loading = false;
                s.run_search(cx);
            });
        })
        .detach();
        Self { query, providers: Vec::new(), loading: true, no_links, hits: Vec::new(), selected: None, _query_sub: Some(sub) }
    }

    fn run_search(&mut self, cx: &mut Context<Self>) {
        let q = self.query.read(cx).value().to_string();
        self.hits.clear();
        self.selected = None;
        if q.trim().is_empty() {
            cx.notify();
            return;
        }
        for (link, p) in &self.providers {
            for e in p.search(&q) {
                if self.hits.len() >= MAX_HITS {
                    break;
                }
                self.hits.push(Hit {
                    snap_name: p.name.clone(),
                    file: link.file.clone(),
                    root: link.folder.is_dir().then(|| link.folder.clone()),
                    rel: p.relative_key(e.path()),
                    name: e.entry.name.to_string(),
                    size: e.entry.size,
                    is_dir: e.entry.is_dir(),
                });
            }
            if self.hits.len() >= MAX_HITS {
                break;
            }
        }
        cx.notify();
    }

    fn open_hit(&mut self, i: usize, cx: &mut Context<Self>) {
        let Some(h) = self.hits.get(i) else { return };
        cx.emit(SnapshotSearchEvent::OpenSnapshot { file: h.file.clone(), root: h.root.clone() });
    }
}

impl Render for SnapshotSearch {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = Palette::for_window(window);
        let header = h_flex()
            .px_4()
            .py_3()
            .gap_2()
            .items_center()
            .border_b_1()
            .border_color(p.divider)
            .child(Icon::new(L::Camera).size(px(18.)).text_color(p.text_secondary))
            .child(
                v_flex()
                    .flex_1()
                    .child(div().text_sm().font_weight(FontWeight::SEMIBOLD).child(t!("Tüm anlık görüntülerde ara")))
                    .child(div().text_xs().text_color(p.text_secondary).child(t!("Silinen bir dosyayı her anlık görüntüyü tek tek açmadan bulun"))),
            )
            .child(
                div()
                    .id("ss-close")
                    .size(px(28.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(theme::RADIUS_SM)
                    .cursor_pointer()
                    .hover(|s| s.bg(p.hover))
                    .child(Icon::new(L::X).size(px(14.)))
                    .on_click(cx.listener(|_, _, _, cx| cx.emit(SnapshotSearchEvent::Close))),
            );
        let search_row = h_flex()
            .px_4()
            .py_2()
            .gap_2()
            .items_center()
            .border_b_1()
            .border_color(p.divider)
            .child(Icon::new(L::Search).size(px(15.)).text_color(p.text_secondary))
            .child(div().flex_1().child(Input::new(&self.query)));
        let body: AnyElement = if self.no_links {
            div()
                .flex_1()
                .flex()
                .items_center()
                .justify_center()
                .text_color(p.text_secondary)
                .child(t!("Henüz hatırlanan anlık görüntü yok — önce bir klasöre sağ tıklayıp “Anlık görüntü oluştur…” seçin."))
                .into_any_element()
        } else if self.loading {
            div().flex_1().flex().items_center().justify_center().text_color(p.text_secondary).child(t!("Anlık görüntüler yükleniyor…")).into_any_element()
        } else if self.hits.is_empty() {
            div()
                .flex_1()
                .flex()
                .items_center()
                .justify_center()
                .text_color(p.text_secondary)
                .child(if self.query.read(cx).value().trim().is_empty() { t!("Aramak için yukarıya yazın.").to_string() } else { t!("Sonuç bulunamadı.").to_string() })
                .into_any_element()
        } else {
            let mut list = v_flex().id("ss-list").flex_1().min_h_0().overflow_y_scroll().p_1();
            for (i, h) in self.hits.iter().enumerate() {
                let sel = self.selected == Some(i);
                let snap_label = format!("{} — {}", h.snap_name, h.file.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default());
                list = list.child(
                    h_flex()
                        .id(("ss-hit", i))
                        .w_full()
                        .h(px(30.))
                        .px_3()
                        .gap_2()
                        .items_center()
                        .rounded(theme::RADIUS_SM)
                        .text_sm()
                        .cursor_pointer()
                        .when(sel, |d| d.bg(p.selection))
                        .when(!sel, |d| d.hover(|s| s.bg(p.hover)))
                        .on_click(cx.listener(move |this, ev: &ClickEvent, _, cx| {
                            this.selected = Some(i);
                            if ev.click_count() >= 2 {
                                this.open_hit(i, cx);
                            }
                            cx.notify();
                        }))
                        .child(Icon::new(if h.is_dir { L::Folder } else { L::File }).size(px(15.)).text_color(p.text_secondary))
                        .child(div().flex_1().min_w_0().overflow_hidden().text_ellipsis().whitespace_nowrap().child(h.name.clone()))
                        .child(
                            div()
                                .min_w_0()
                                .overflow_hidden()
                                .text_ellipsis()
                                .whitespace_nowrap()
                                .text_xs()
                                .text_color(p.text_tertiary)
                                .child(h.rel.clone()),
                        )
                        .child(div().w(px(76.)).flex_shrink_0().text_right().text_color(p.text_secondary).child(if h.is_dir { String::new() } else { rf_core::format::size(h.size) }))
                        .child(
                            div()
                                .w(px(220.))
                                .flex_shrink_0()
                                .min_w_0()
                                .overflow_hidden()
                                .text_ellipsis()
                                .whitespace_nowrap()
                                .text_xs()
                                .text_color(p.text_tertiary)
                                .child(snap_label),
                        ),
                );
            }
            list.into_any_element()
        };
        let count = if self.hits.is_empty() { String::new() } else { format!("{} {}", self.hits.len(), t!("sonuç")) };
        v_flex()
            .w(px(760.))
            .h(px(480.))
            .bg(p.window_bg)
            .rounded(theme::RADIUS)
            .border_1()
            .border_color(p.border)
            .shadow_lg()
            .overflow_hidden()
            .child(header)
            .child(search_row)
            .child(div().flex_1().min_h_0().flex().flex_col().child(body))
            .child(
                h_flex()
                    .px_4()
                    .py_2()
                    .gap_2()
                    .items_center()
                    .border_t_1()
                    .border_color(p.divider)
                    .child(div().flex_1().text_xs().text_color(p.text_secondary).child(count))
                    .child(
                        div()
                            .id("ss-open")
                            .px_3()
                            .py_1p5()
                            .rounded(theme::RADIUS_SM)
                            .bg(p.accent)
                            .text_color(p.accent_text)
                            .text_sm()
                            .cursor_pointer()
                            .hover(|s| s.opacity(0.85))
                            .on_click(cx.listener(|this, _, _, cx| {
                                if let Some(i) = this.selected {
                                    this.open_hit(i, cx);
                                }
                            }))
                            .child(t!("Anlık görüntüyü aç")),
                    ),
            )
            .into_any_element()
    }
}
