//! Snapshot browsing UI: importing a `Snapshot_*.json`, the "Browsing
//! Snapshot" banner, and comparing two snapshots.
//!
//! The listing itself lives in `FolderView::load_inner` (a `Location::Snapshot`
//! branch serving `SnapshotProvider::list`); this module is the entry points
//! around it. Snapshot entries are read-only by construction: Delete /
//! Rename / Move / Open-With are disabled in the menu and guarded in the
//! operations (see `selection_has_snapshot`), and a detached entry's virtual
//! path never reaches a file-system operation.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use gpui_kit::assets::IconName as L;
use gpui_kit::component::{Icon, h_flex, v_flex};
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
    cx.spawn(async move |_, cx| {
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
            // A remembered snapshot re-opens linked to its folder when
            // that folder is still there (the create/load flows store
            // the link in Settings); otherwise it stays detached.
            let linked_root = cx
                .global::<crate::settings::Settings>()
                .snapshot_links
                .iter()
                .find(|l| l.file == path)
                .and_then(|l| l.folder.is_dir().then(|| l.folder.clone()));
            if let Some(root) = linked_root {
                open_snapshot_file(v, path, Some(root), cx);
                return;
            }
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
        cx.spawn(async move |_, cx| {
            let Ok(Some(root)) = receive.await else { return };
            let _ = me.update(cx, |v, cx| {
                let dir = root.clone();
                let file_c = file.clone();
                v.navigate(Location::Snapshot { name, file, root: Some(root.clone()), dir }, cx);
                // Remember the link, so "Load snapshot" on this folder
                // re-opens this file linked, and the daily updater knows it.
                let now = std::fs::metadata(&file_c)
                    .and_then(|m| m.modified())
                    .ok()
                    .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                    .map(|d| d.as_millis() as i64)
                    .unwrap_or_else(|| chrono::Utc::now().timestamp_millis());
                crate::settings::update(cx, |s| remember_link(&mut s.snapshot_links, root, file_c, now));
            });
        })
        .detach();
    }

    /// The banner's "Bağlantıyı kaldır": back to detached (offline) browsing.
    pub(crate) fn unmap_snapshot(&mut self, cx: &mut Context<Self>) {
        let Some((name, file, _, _)) = self.snapshot_info() else { return };
        // Detached again: the folder link is forgotten too, so "Load
        // snapshot" on the folder falls back to the picker.
        let file_c = file.clone();
        crate::settings::update(cx, |s| s.snapshot_links.retain(|l| l.file != file_c));
        let dir = rf_core::snapshot::virtual_root(&name);
        self.navigate(Location::Snapshot { name, file, root: None, dir }, cx);
    }

    /// The banner's "HTML olarak dışa aktar…": save this snapshot as
    /// one self-contained HTML page (browsable tree, sizes/dates, no
    /// live file access) that can be opened in a browser or sent to
    /// someone. The JSON is re-read and rendered off the UI thread.
    pub(crate) fn export_snapshot_html(&mut self, cx: &mut Context<Self>) {
        let Some((name, file, _, _)) = self.snapshot_info() else { return };
        let (send, receive) = futures::channel::oneshot::channel();
        let title = t!("Anlık görüntüyü HTML olarak kaydet");
        let files = t!("HTML dosyaları");
        let clean: String = name
            .chars()
            .map(|c| {
                if "<>:\"/\\|?*".contains(c) || (c as u32) < 32 {
                    '_'
                } else {
                    c
                }
            })
            .collect();
        let default_name = format!("Snapshot_{clean}.html");
        rf_win::sta::run(move |owner| {
            let _ = send.send(rf_win::dialogs::pick(
                owner,
                title,
                rf_win::dialogs::Pick::Save { filters: &[(files, "*.html")], default_name: &default_name },
            ));
        });
        let me = cx.entity().downgrade();
        cx.spawn(async move |_, cx| {
            let Ok(Some(dest)) = receive.await else { return };
            let computed = cx
                .background_executor()
                .spawn(async move {
                    let text = std::fs::read_to_string(&file).map_err(|e| e.to_string())?;
                    let snap = rf_core::snapshot::Snapshot::parse(&text).map_err(|e| e.to_string())?;
                    let html = rf_core::snapshot::to_html(&snap);
                    std::fs::write(&dest, html).map_err(|e| e.to_string())?;
                    Ok::<_, String>(dest)
                })
                .await;
            match computed {
                Ok(dest) => {
                    let _ = me.update(cx, |_, cx| {
                        let saved = dest.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                        crate::status_center::start(cx, format!("{}: {saved}", t!("HTML olarak kaydedildi")), move |_| Ok(true));
                    });
                }
                Err(why) => {
                    let _ = me.update(cx, |_, cx| {
                        crate::status_center::start(cx, t!("HTML olarak kaydedilemedi").to_string(), move |_| Err(anyhow::anyhow!(why)));
                    });
                }
            }
        })
        .detach();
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
        cx.spawn(async move |_, cx| {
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
        let btn = |id: &'static str, label: &'static str, icon: L, f: fn(&mut FolderView, &mut Context<FolderView>)| {
            div()
                .id(id)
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
        // Where snapshots are saved, so the location is visible, not a
        // path the user has to guess: `<portable root>\data\snapshots\`,
        // else `%APPDATA%\rustyfiles\snapshots\`.
        let snaps_line = snapshots_dir().map(|d| {
            div()
                .px_3()
                .pb_1()
                .text_xs()
                .text_color(p.text_secondary)
                .child(format!("{}: {}", t!("Anlık görüntüler"), d.display()))
        });
        let row = h_flex()
            .gap_2()
            .items_center()
            .px_3()
            .py_2()
            .child(Icon::new(L::Camera).size(px(14.)).text_color(p.text_secondary))
            .child(div().flex_1().min_w_0().text_xs().text_color(p.text).child(text))
            .child(btn("snap-map", map_label, map_icon, map_fn))
            .child(btn("snap-compare", t!("Karşılaştır…"), L::GitCompareArrows, FolderView::compare_snapshot))
            .child(btn("snap-export", t!("HTML olarak dışa aktar…"), L::Share2, FolderView::export_snapshot_html))
            .child(btn("snap-folder", t!("Anlık görüntü klasörünü aç"), L::FolderOpen, crate::snapshot_ui::open_snapshots_folder));
        // A linked snapshot also offers its live folder: one click
        // shows the live listing once (the link is kept, so coming
        // back shows the snapshot again).
        let row = match root {
            Some(_) => row.child(btn("snap-live", t!("Canlı klasörü göster"), L::Folder, crate::snapshot_ui::show_live_folder)),
            None => row,
        };
        Some(
            v_flex()
                .bg(p.tile_bg)
                .border_b_1()
                .border_color(p.border)
                .child(row)
                .children(snaps_line)
                .into_any_element(),
        )
    }
}

/// Where created snapshots live: `<root>\data\snapshots\` for a portable
/// copy (the same local storage as the settings — `portable.rs`, issue
/// 71), else `%APPDATA%\rustyfiles\snapshots\`. Never `%APPDATA%` when
/// portable.
pub(crate) fn snapshots_dir() -> Option<std::path::PathBuf> {
    crate::settings::app_dir().map(|d| d.join("snapshots"))
}

/// Two folder paths naming the same folder (Windows paths are
/// case-insensitive; trailing separators do not matter).
pub(crate) fn same_folder(a: &std::path::Path, b: &std::path::Path) -> bool {
    fn norm(p: &std::path::Path) -> String {
        p.to_string_lossy().trim_end_matches(['\\', '/']).to_string()
    }
    norm(a).eq_ignore_ascii_case(&norm(b))
}

/// Remember (or refresh) a folder -> snapshot-file link in Settings.
/// A folder has at most one remembered snapshot: creating a new one
/// replaces the old link. A fresh link has no change counts.
fn remember_link(links: &mut Vec<rf_core::snapshot::SnapshotLink>, folder: std::path::PathBuf, file: std::path::PathBuf, now_ms: i64) {
    if let Some(l) = links.iter_mut().find(|l| same_folder(&l.folder, &folder)) {
        l.file = file;
        l.updated_ms = now_ms;
        l.last_added = 0;
        l.last_removed = 0;
        l.last_changed = 0;
    } else {
        links.push(rf_core::snapshot::SnapshotLink { folder, file, updated_ms: now_ms, last_added: 0, last_removed: 0, last_changed: 0 });
    }
}

/// The remembered snapshot for a folder, when the file is still there.
pub(crate) fn linked_snapshot(folder: &std::path::Path, cx: &gpui::App) -> Option<rf_core::snapshot::SnapshotLink> {
    cx.global::<crate::settings::Settings>()
        .snapshot_links
        .iter()
        .find(|l| same_folder(&l.folder, folder) && l.file.is_file())
        .cloned()
}

/// The snapshot location for a folder with a remembered snapshot, so
/// returning to the folder (same tab, another tab, after a restart)
/// shows its snapshot again instead of the live folder. `None` when
/// there is no remembered snapshot, the file is gone, or it no longer
/// parses — then the live folder is shown, never an error. The name
/// comes from the file itself (a few-MB JSON parses in milliseconds,
/// as the load branch already does on a cache miss).
pub(crate) fn snapshot_location_for_folder(folder: &std::path::Path, cx: &gpui::App) -> Option<Location> {
    let link = linked_snapshot(folder, cx)?;
    let text = std::fs::read_to_string(&link.file).ok()?;
    let snap = rf_core::snapshot::Snapshot::parse(&text).ok()?;
    Some(Location::Snapshot { name: snap.name, file: link.file, root: Some(folder.to_path_buf()), dir: folder.to_path_buf() })
}

/// The snapshot banner's "Show live folder": the linked folder's live
/// listing, once — `load` consumes the flag, so leaving and coming
/// back shows the snapshot again. The link itself is kept, so the
/// daily updater and "Load snapshot" keep working.
pub(crate) fn show_live_folder(view: &mut FolderView, cx: &mut Context<FolderView>) {
    let Some((_, _, Some(root), _)) = view.snapshot_info() else { return };
    view.show_live_once = true;
    view.navigate(Location::Path(root), cx);
}

/// Open the folder snapshots are saved in, as a live listing in the
/// app: `<portable root>\data\snapshots\`, else
/// `%APPDATA%\rustyfiles\snapshots\`. Used by the banner and the
/// background menu, so the location is one click away instead of a
/// path the user has to guess.
pub(crate) fn open_snapshots_folder(view: &mut FolderView, cx: &mut Context<FolderView>) {
    let Some(dir) = snapshots_dir() else { return };
    let _ = std::fs::create_dir_all(&dir);
    view.navigate(Location::Path(dir), cx);
}

/// Read + parse a snapshot file off the UI thread, then browse it
/// (linked to `root` when given, detached otherwise).
pub(crate) fn open_snapshot_file(view: &mut FolderView, file: std::path::PathBuf, root: Option<std::path::PathBuf>, cx: &mut Context<FolderView>) {
    let me = cx.entity().downgrade();
    cx.spawn(async move |_, cx| {
        let parsed = cx
            .background_executor()
            .spawn(async move {
                let text = std::fs::read_to_string(&file).map_err(|e| e.to_string())?;
                let provider = rf_core::snapshot::SnapshotProvider::from_json(&text, root.as_deref()).map_err(|e| e.to_string())?;
                Ok::<_, String>((file, root, provider))
            })
            .await;
        match parsed {
            Ok((file, root, provider)) => {
                let _ = me.update(cx, |v, cx| {
                    let name = provider.name.clone();
                    let dir = provider.root_path();
                    v.snapshot_cache = Some((file.clone(), root.clone(), Arc::new(provider)));
                    v.navigate(Location::Snapshot { name, file, root, dir }, cx);
                });
            }
            Err(why) => {
                let _ = me.update(cx, |_, cx| {
                    crate::status_center::start(cx, t!("Anlık görüntü açılamadı").to_string(), move |_| Err(anyhow::anyhow!(why)));
                });
            }
        }
    })
    .detach();
}

/// Right-click a folder -> "Create snapshot…": walk the folder on a
/// background thread (the Status Center shows progress; the UI never
/// blocks), write `Snapshot_*.json` into the snapshots folder, and
/// remember the folder -> file link so the daily updater and "Load
/// snapshot" find it. A cancelled or failed build writes nothing.
pub(crate) fn create_snapshot(view: &mut FolderView, folder: std::path::PathBuf, cx: &mut Context<FolderView>) {
    let Some(dir) = snapshots_dir() else { return };
    let _ = view;
    let name = folder
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| folder.to_string_lossy().into_owned());
    let title = format!("{}: {name}", t!("Anlık görüntü oluşturuluyor"));
    let done: Arc<std::sync::Mutex<Option<(std::path::PathBuf, std::path::PathBuf, i64)>>> = Arc::new(std::sync::Mutex::new(None));
    let done_w = done.clone();
    crate::status_center::start_with(
        cx,
        title,
        move |tracker| {
            let (snap, _stats) = rf_core::snapshot::build_snapshot(
                &folder,
                &|n, cur| (tracker.on_progress)(0, n as u32, Some(cur.to_string())),
                &|| tracker.cancel.load(Ordering::Relaxed),
            )
            .map_err(|e| anyhow::anyhow!(e.to_string()))?;
            let json = rf_core::snapshot::to_json(&snap).map_err(|e| anyhow::anyhow!(e.to_string()))?;
            std::fs::create_dir_all(&dir).map_err(|e| anyhow::anyhow!(e.to_string()))?;
            let file = rf_core::snapshot::unique_snapshot_path(&dir, &rf_core::snapshot::snapshot_file_name(&snap.name));
            rf_core::snapshot::write_snapshot_file(&file, &json).map_err(|e| anyhow::anyhow!(e.to_string()))?;
            let now = chrono::Utc::now().timestamp_millis();
            *done_w.lock().unwrap() = Some((folder.clone(), file, now));
            Ok(true)
        },
        Some(Box::new(move |ok, cx| {
            if !ok {
                return;
            }
            let Some((folder, file, now)) = done.lock().unwrap().take() else { return };
            // The completion note carries the full saved path, so the
            // user can see where the snapshot went without guessing.
            let saved = format!("{}: {}", t!("Anlık görüntü kaydedildi"), file.display());
            crate::settings::update(cx, |s| remember_link(&mut s.snapshot_links, folder, file, now));
            crate::status_center::start(cx, saved, move |_| Ok(true));
        })),
    );
}

/// Right-click a folder -> "Load snapshot": the remembered snapshot
/// for this folder opens linked to it (real paths, so files that are
/// still there open); with no remembered snapshot, the Import picker
/// is offered instead. Detached mode stays the fallback.
pub(crate) fn load_snapshot_for_folder(view: &mut FolderView, folder: std::path::PathBuf, cx: &mut Context<FolderView>) {
    let linked = linked_snapshot(&folder, cx);
    match linked.filter(|_| folder.is_dir()) {
        Some(link) => open_snapshot_file(view, link.file, Some(folder), cx),
        None => import_snapshot(view, cx),
    }
}

/// One daily refresh: rescan the folder against its stored snapshot,
/// rewrite the same file atomically, and report what changed. The old
/// file is never deleted: a failed build, parse or write leaves it
/// untouched, and the error comes back as a string for the quiet note.
fn refresh_one(link: rf_core::snapshot::SnapshotLink) -> (rf_core::snapshot::SnapshotLink, Result<(usize, usize, usize), String>) {
    let out = (|| -> Result<(usize, usize, usize), String> {
        if !link.folder.is_dir() {
            return Err(t!("Klasör bulunamadı").to_string());
        }
        let text = std::fs::read_to_string(&link.file).map_err(|e| e.to_string())?;
        let old = rf_core::snapshot::Snapshot::parse(&text).map_err(|e| e.to_string())?;
        let old_provider = rf_core::snapshot::SnapshotProvider::from_snapshot(&old, Some(&link.folder));
        let (fresh, _) = rf_core::snapshot::refresh_snapshot(&old, &link.folder, &|_, _| {}, &|| false).map_err(|e| e.to_string())?;
        let new_provider = rf_core::snapshot::SnapshotProvider::from_snapshot(&fresh, Some(&link.folder));
        let d = rf_core::snapshot::diff(&old_provider, &new_provider);
        let json = rf_core::snapshot::to_json(&fresh).map_err(|e| e.to_string())?;
        rf_core::snapshot::write_snapshot_file(&link.file, &json).map_err(|e| e.to_string())?;
        Ok((d.added.len(), d.removed.len(), d.changed.len()))
    })();
    (link, out)
}

/// Start the once-per-process daily snapshot updater: a check on app
/// start, then every hour while the app runs. Quiet: a Status Center
/// note only when a snapshot was actually updated or failed; nothing
/// when nothing was due. It never runs while another operation is
/// active (a copy, a hash, a create), and it never deletes a snapshot
/// on failure — the old file stays. Default on; Settings -> Files &
/// folders -> "Anlık görüntüler her gün güncellensin" turns it off.
pub(crate) fn schedule_daily_updates(cx: &mut gpui::App) {
    static STARTED: AtomicBool = AtomicBool::new(false);
    if STARTED.swap(true, Ordering::SeqCst) {
        return;
    }
    cx.spawn(async move |cx| loop {
        // Cheap reads on the UI thread: enabled? anything linked?
        // anything else running? anything due?
        let plan = cx.update(|cx| {
            let s = cx.global::<crate::settings::Settings>();
            if !s.snapshot_daily_update || s.snapshot_links.is_empty() {
                return None;
            }
            let running = cx.try_global::<crate::status_center::OpsGlobal>().map_or(0, |g| g.0.read(cx).running());
            if running > 0 {
                return None;
            }
            let now = chrono::Utc::now().timestamp_millis();
            let due: Vec<rf_core::snapshot::SnapshotLink> =
                s.snapshot_links.iter().filter(|l| rf_core::snapshot::is_due(l.updated_ms, now)).cloned().collect();
            if due.is_empty() {
                return None;
            }
            Some((now, due))
        });
        let Some((now, due)) = plan else {
            cx.background_executor().timer(std::time::Duration::from_secs(3600)).await;
            continue;
        };
        // The rescans run off the UI thread, one folder at a time.
        let results = cx
            .background_executor()
            .spawn(async move {
                let mut out = Vec::new();
                for link in due {
                    out.push(refresh_one(link));
                }
                out
            })
            .await;
        let _ = cx.update(|cx| {
            let mut updated: Vec<String> = Vec::new();
            let mut failed: Vec<String> = Vec::new();
            for (link, res) in results {
                match res {
                    Ok((added, removed, changed)) => {
                        updated.push(
                            link.folder
                                .file_name()
                                .map(|n| n.to_string_lossy().into_owned())
                                .unwrap_or_else(|| link.folder.to_string_lossy().into_owned()),
                        );
                        // Only record the update if nothing newer
                        // replaced this link meanwhile (a manual
                        // create wins over the background refresh).
                        crate::settings::update(cx, |s| {
                            if let Some(l) = s.snapshot_links.iter_mut().find(|l| l.file == link.file) {
                                if l.updated_ms == link.updated_ms {
                                    l.updated_ms = now;
                                    l.last_added = added;
                                    l.last_removed = removed;
                                    l.last_changed = changed;
                                }
                            }
                        });
                    }
                    Err(why) => failed.push(format!("{}: {why}", link.folder.display())),
                }
            }
            if updated.is_empty() && failed.is_empty() {
                return;
            }
            if !failed.is_empty() {
                let detail = format!("{} — {}", t!("Anlık görüntü güncellenemedi"), failed.join("; "));
                crate::status_center::start(cx, t!("Anlık görüntü güncelleme").to_string(), move |_| Err(anyhow::anyhow!(detail)));
            } else {
                let title = format!("{}: {}", t!("Anlık görüntü güncellendi"), updated.join(", "));
                crate::status_center::start(cx, title, move |_| Ok(true));
            }
        });
        cx.background_executor().timer(std::time::Duration::from_secs(3600)).await;
    })
    .detach();
}

impl FolderView {
    /// The "N changed since yesterday" strip above a real folder whose
    /// remembered snapshot the daily updater refreshed with changes
    /// (added / removed / changed, from the link's stored counts).
    /// Quiet: no popup, just this strip on the folder itself, plus the
    /// Status Center note the updater already left. `None` when the
    /// folder has no remembered snapshot or no recorded changes.
    pub(crate) fn snapshot_changes_banner(&mut self, p: &Palette, cx: &mut Context<Self>) -> Option<AnyElement> {
        let Location::Path(dir) = self.location().clone() else { return None };
        let link = linked_snapshot(&dir, cx)?;
        let n = link.last_total();
        if n == 0 {
            return None;
        }
        let text = format!(
            "{}: {} — {} {}, {} {}, {} {}",
            t!("Son anlık görüntü güncellemesinden beri"),
            n,
            link.last_added,
            t!("eklendi"),
            link.last_removed,
            t!("silindi"),
            link.last_changed,
            t!("değişti")
        );
        let btn = |id: &'static str, label: &'static str, icon: L, f: fn(&mut FolderView, &mut Context<FolderView>)| {
            div()
                .id(id)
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
                .child(btn("snap-changes-view", t!("Değişiklikleri gör…"), L::GitCompareArrows, FolderView::show_snapshot_changes))
                .child(btn("snap-changes-dismiss", t!("Kapat"), L::X, FolderView::dismiss_snapshot_changes))
                .into_any_element(),
        )
    }

    /// The banner's "Kapat": forget the recorded change counts for this
    /// folder (the snapshot itself stays remembered).
    pub(crate) fn dismiss_snapshot_changes(&mut self, cx: &mut Context<Self>) {
        let Location::Path(dir) = self.location().clone() else { return };
        crate::settings::update(cx, |s| {
            if let Some(l) = s.snapshot_links.iter_mut().find(|l| same_folder(&l.folder, &dir)) {
                l.last_added = 0;
                l.last_removed = 0;
                l.last_changed = 0;
            }
        });
    }

    /// The banner's "Değişiklikleri gör…": rescan the folder now (no
    /// write) and open the diff view against the stored snapshot, so
    /// the note's counts can be inspected file by file. When nothing
    /// differs any more (the counts were stale), the Status Center says so.
    pub(crate) fn show_snapshot_changes(&mut self, cx: &mut Context<Self>) {
        let Location::Path(dir) = self.location().clone() else { return };
        let Some(link) = linked_snapshot(&dir, cx) else { return };
        let me = cx.entity().downgrade();
        cx.spawn(async move |_, cx| {
            let computed = cx
                .background_executor()
                .spawn(async move {
                    let text = std::fs::read_to_string(&link.file).map_err(|e| e.to_string())?;
                    let old_snap = rf_core::snapshot::Snapshot::parse(&text).map_err(|e| e.to_string())?;
                    let old = rf_core::snapshot::SnapshotProvider::from_snapshot(&old_snap, Some(&link.folder));
                    let (fresh, _) = rf_core::snapshot::refresh_snapshot(&old_snap, &link.folder, &|_, _| {}, &|| false).map_err(|e| e.to_string())?;
                    let new = rf_core::snapshot::SnapshotProvider::from_snapshot(&fresh, Some(&link.folder));
                    let diff = rf_core::snapshot::diff(&old, &new);
                    Ok::<_, String>((old.name.clone(), diff))
                })
                .await;
            let Ok((old_name, diff)) = computed else { return };
            let _ = me.update(cx, |_, cx| {
                if diff.is_empty() {
                    crate::status_center::start(cx, t!("Anlık görüntü ile klasör arasında fark yok").to_string(), move |_| Ok(true));
                    return;
                }
                cx.emit(FolderEvent::ShowSnapshotDiff { old_name, new_name: t!("Şimdiki durum").to_string(), diff });
            });
        })
        .detach();
    }
}
