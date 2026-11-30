//! Snapshot browsing UI: importing a `Snapshot_*.json`, the "Browsing
//! Snapshot" banner, and comparing two snapshots.
//!
//! The listing itself lives in `FolderView::load_inner` (a `Location::Snapshot`
//! branch serving `SnapshotProvider::list`); this module is the entry points
//! around it. Snapshot entries are read-only by construction: Delete /
//! Rename / Move / Open-With are disabled in the menu and guarded in the
//! operations (see `selection_has_snapshot`), and a detached entry's virtual
//! path never reaches a file-system operation.

use std::path::PathBuf;
use std::sync::Arc;

use gpui_kit::assets::IconName as L;
use gpui_kit::component::{Icon, h_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use rf_core::Location;

use crate::folder_view::{FolderEvent, FolderView};
use crate::t;
use crate::theme::Palette;

/// Pick a `Snapshot_*.json` and browse it, detached (offline) by default:
/// no real folder is needed, the entries are virtual `snapshot://…` paths.
/// The banner offers mapping it onto a real folder afterwards.
pub(crate) fn import_snapshot(view: &mut FolderView, cx: &mut Context<FolderView>) {
    let (send, receive) = futures::channel::oneshot::channel();
    let (title, files, json) = (t!("Anlık görüntü aç"), t!("Anlık görüntü dosyaları"), t!("JSON dosyaları"));
    rf_win::sta::run(move |owner| {
        let _ = send.send(rf_win::dialogs::pick(
            owner,
            title,
            rf_win::dialogs::Pick::File { filters: &[(files, "Snapshot_*.json"), (json, "*.json")] },
        ));
    });
    let me = cx.entity().downgrade();
    cx.spawn(async move |cx| {
        let Ok(Some(path)) = receive.await else { return };
        let parsed = cx
            .background_executor()
            .spawn(async move {
                let text = std::fs::read_to_string(&path).map_err(|e| e.to_string())?;
                let provider = rf_core::snapshot::SnapshotProvider::from_json(&text, None).map_err(|e| e.to_string())?;
                Ok::<_, String>((path, provider))
            })
            .await;
        let Ok((path, provider)) = parsed else {
            // A file that is not a snapshot (or cannot be read): say so in
            // the Status Center instead of silently staying put.
            let why = parsed.unwrap_err();
            let _ = me.update(cx, |_, cx| {
                crate::status_center::start(cx, t!("Anlık görüntü açılamadı").to_string(), move |_| Err(anyhow::anyhow!(why)));
            });
            return;
        };
        let _ = me.update(cx, |v, cx| {
            let name = provider.name.clone();
            let dir = provider.root_path();
            v.snapshot_cache = Some((path.clone(), None, Arc::new(provider)));
            v.navigate(Location::Snapshot { name, file: path, root: None, dir }, cx);
        });
    })
    .detach();
}

impl FolderView {
    /// Double-click / Enter on a snapshot entry: a folder navigates within
    /// the snapshot; a file opens when it really exists on disk (mapped
    /// snapshot), otherwise the Status Center says it is offline. A
    /// detached entry never reaches the shell.
    pub(crate) fn open_snapshot_entry(&mut self, ei: u32, cx: &mut Context<Self>) {
        let Some((name, file, root, dir)) = self.snapshot_info() else { return };
        let Some(path) = self.path_of(ei) else { return };
        let Some(e) = self.entries.get(ei as usize) else { return };
        if e.is_dir() {
            self.navigate(Location::Snapshot { name, file, root, dir: path }, cx);
            return;
        }
        if rf_core::snapshot::is_virtual_path(&path) || !path.exists() {
            // (the name test first: `exists` on a place that has to wake up holds the UI thread,
            // but a snapshot file is either mapped locally or virtual, so this stays cheap)
            crate::status_center::start(cx, t!("Dosya çevrimdışı").to_string(), |_| {
                Err(anyhow::anyhow!(t!(
                    "Bu dosya anlık görüntüde var ama diskte yok: sürücü bağlı değil ya da dosya silinmiş."
                )))
            });
            return;
        }
        let _ = dir;
        crate::folder_view::open_in_background(path, cx);
    }

    /// The banner's "Klasöre bağla…": pick the real folder this snapshot was
    /// taken of, so entries gain real paths (Open / Copy work on the files
    /// that are still there). The provider is re-parsed by the load branch
    /// (the cache key includes the root).
    pub(crate) fn remap_snapshot(&mut self, cx: &mut Context<Self>) {
        let Some((name, file, _, _)) = self.snapshot_info() else { return };
        let (send, receive) = futures::channel::oneshot::channel();
        let title = t!("Anlık görüntünün klasörünü seçin");
        rf_win::sta::run(move |owner| {
            let _ = send.send(rf_win::dialogs::pick(owner, title, rf_win::dialogs::Pick::Folder));
        });
        let me = cx.entity().downgrade();
        cx.spawn(async move |cx| {
            let Ok(Some(root)) = receive.await else { return };
            let _ = me.update(cx, |v, cx| {
                let dir = root.clone();
                v.navigate(Location::Snapshot { name, file, root: Some(root), dir }, cx);
            });
        })
        .detach();
    }

    /// The banner's "Bağlantıyı kaldır": back to detached (offline) browsing.
    pub(crate) fn unmap_snapshot(&mut self, cx: &mut Context<Self>) {
        let Some((name, file, _, _)) = self.snapshot_info() else { return };
        let dir = rf_core::snapshot::virtual_root(&name);
        self.navigate(Location::Snapshot { name, file, root: None, dir }, cx);
    }

    /// The banner's "Karşılaştır…": pick a second snapshot of the same folder
    /// and show what changed since this one. Both providers are keyed by
    /// relative path, so the two files may have different names/dates.
    pub(crate) fn compare_snapshot(&mut self, cx: &mut Context<Self>) {
        let Some((name, file, root, _)) = self.snapshot_info() else { return };
        let Some(old) = self.snapshot_cached(&file, root.as_deref()) else { return };
        let (send, receive) = futures::channel::oneshot::channel();
        let (title, files, json) = (t!("Karşılaştırılacak anlık görüntüyü seçin"), t!("Anlık görüntü dosyaları"), t!("JSON dosyaları"));
        rf_win::sta::run(move |owner| {
            let _ = send.send(rf_win::dialogs::pick(
                owner,
                title,
                rf_win::dialogs::Pick::File { filters: &[(files, "Snapshot_*.json"), (json, "*.json")] },
            ));
        });
        let me = cx.entity().downgrade();
        cx.spawn(async move |cx| {
            let Ok(Some(path)) = receive.await else { return };
            let root2 = root.clone();
            let computed = cx
                .background_executor()
                .spawn(async move {
                    let text = std::fs::read_to_string(&path).map_err(|e| e.to_string())?;
                    let new = rf_core::snapshot::SnapshotProvider::from_json(&text, root2.as_deref()).map_err(|e| e.to_string())?;
                    let diff = rf_core::snapshot::diff(&old, &new);
                    Ok::<_, String>((new.name.clone(), diff))
                })
                .await;
            let Ok((new_name, diff)) = computed else { return };
            let _ = me.update(cx, |_, cx| {
                cx.emit(FolderEvent::ShowSnapshotDiff { old_name: name, new_name, diff });
            });
        })
        .detach();
    }

    /// The strip above a snapshot listing: which file it is, whether it is
    /// mapped onto a real folder or offline, and the map / compare actions.
    /// `None` outside a snapshot location.
    pub(crate) fn snapshot_banner(&mut self, p: &Palette, cx: &mut Context<Self>) -> Option<AnyElement> {
        let (name, file, root, _) = self.snapshot_info()?;
        let file_name = file.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| file.to_string_lossy().into_owned());
        let dropped = self
            .snapshot_cached(&file, root.as_deref())
            .map(|prov| prov.dropped)
            .unwrap_or(0);
        let state = match &root {
            Some(r) => format!("{} {}", t!("Bağlı klasör:"), r.display()),
            None => t!("Çevrimdışı — salt okunur").to_string(),
        };
        let dropped_note = (dropped > 0).then(|| format!("{}: {dropped}", t!("derinlik sınırı nedeniyle atlanan öğe")));
        let text = format!("{}: {file_name} — {state}", t!("Anlık görüntü"));
        let text = match dropped_note {
            Some(n) => format!("{text} ({n})"),
            None => text,
        };
        let _ = name;
        let btn = |label: &'static str, icon: L, f: fn(&mut FolderView, &mut Context<FolderView>)| {
            div()
                .id(("snap-btn", label))
                .px_2()
                .py_1()
                .rounded(px(6.))
                .border_1()
                .border_color(p.border)
                .cursor_pointer()
                .hover(|s| s.bg(p.hover))
                .on_click(cx.listener(move |this, _, _, cx| f(this, cx)))
                .child(
                    h_flex()
                        .gap_1()
                        .items_center()
                        .child(Icon::new(icon).size(px(13.)).text_color(p.text_secondary))
                        .child(div().text_xs().text_color(p.text).child(label)),
                )
        };
        let (map_label, map_icon, map_fn): (&'static str, L, fn(&mut FolderView, &mut Context<FolderView>)) = match root {
            Some(_) => (t!("Bağlantıyı kaldır"), L::Unlink, FolderView::unmap_snapshot),
            None => (t!("Klasöre bağla…"), L::Link, FolderView::remap_snapshot),
        };
        Some(
            h_flex()
                .gap_2()
                .items_center()
                .px_3()
                .py_2()
                .bg(p.tile_bg)
                .border_b_1()
                .border_color(p.border)
                .child(Icon::new(L::Camera).size(px(14.)).text_color(p.text_secondary))
                .child(div().flex_1().min_w_0().text_xs().text_color(p.text).child(text))
                .child(btn(map_label, map_icon, map_fn))
                .child(btn(t!("Karşılaştır…"), L::GitCompareArrows, FolderView::compare_snapshot))
                .into_any_element(),
        )
    }
}
