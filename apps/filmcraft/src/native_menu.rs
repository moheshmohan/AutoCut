//! Native macOS menu bar (muda), generated from the command registry — like Premiere, menus live in
//! the system menu bar. Items send command ids to the app's command inbox.

use std::{
    cell::Cell,
    rc::Rc,
    sync::mpsc::{Receiver, channel},
};

use filmcraft_ui_egui::FilmcraftApp;
use filmcraft_ui_egui::menus::{MENUS, MenuItem as Item, NATIVE_APP_MENU, menu_items};
use muda::accelerator::Accelerator;
use muda::{Menu, MenuEvent, MenuItem, PredefinedMenuItem, Submenu};

fn accel(s: &str) -> Option<Accelerator> {
    // Only shortcuts with a modifier become native key equivalents (single keys stay in-app so
    // typing in fields keeps working).
    if !(s.contains("Cmd+") || s.contains("Ctrl+") || s.contains("Alt+")) {
        return None;
    }
    let mapped =
        s.replace("Cmd+", "CmdOrCtrl+").replace(";", "Semicolon").replace("'", "Quote").replace("/", "Slash").replace("=", "Equal").replace("\\", "Backslash");
    mapped.parse().ok()
}

/// The app menu's Quit item: the `app.quit` command (which asks to save unsaved changes) on its
/// shortcut, Cmd+Q unless remapped in the Keyboard Shortcuts editor. The key equivalent is read
/// once, when the menu bar is built: `app.quit` has no menu path, so it is not in the menu tree the
/// updater receives, and a remap shows on the Quit item after the next launch.
fn quit_item(app: &FilmcraftApp) -> (&'static str, Option<Accelerator>) {
    let keys = app.session.shortcuts.primary("app.quit").unwrap_or_else(|| "Cmd+Q".into());
    ("app.quit", accel(&keys))
}

/// Updates native item labels, key equivalents and enablement when the menu tree changes, and
/// the entries of a submenu when items come or go there (a workspace saved, renamed or deleted).
pub type MenuUpdater = Box<dyn FnMut(&[Item])>;

/// The most entries a submenu is emptied of before it is filled again (a bound on the loop).
const MAX_SUBMENU_ENTRIES: usize = 4096;

/// What a submenu holds, in order: a command's item or a nested submenu (by its English name).
#[derive(Clone, Debug, PartialEq)]
enum Child {
    Item(String),
    Menu(String),
}

/// Whether the menu bar's menus (not the app menu's Settings) show `it`.
fn in_menu_bar(it: &Item) -> bool {
    it.path.first().is_some_and(|top| MENUS.contains(&top.as_str())) && !it.id.starts_with("app.settings.")
}

/// Every submenu path of the menu bar, in the order the menus show them, each before its own
/// submenus (`["Window"]`, `["Window", "Workspaces"]`, …).
fn menu_paths(items: &[Item]) -> Vec<Vec<String>> {
    let mut paths: Vec<Vec<String>> = Vec::new();
    for it in items.iter().filter(|i| in_menu_bar(i)) {
        for depth in 1..=it.path.len() {
            let Some(path) = it.path.get(..depth) else { break };
            if !paths.iter().any(|known| known.as_slice() == path) {
                paths.push(path.to_vec());
            }
        }
    }
    paths
}

/// The entries of the submenu at `path`, in order: its own items, and each nested submenu where
/// its first item appears (as the bar is built).
fn children(items: &[Item], path: &[String]) -> Vec<Child> {
    let mut out = Vec::new();
    for it in items.iter().filter(|i| in_menu_bar(i) && i.path.starts_with(path)) {
        let child = match it.path.get(path.len()) {
            None => Child::Item(it.id.clone()),
            Some(name) => Child::Menu(name.clone()),
        };
        if matches!(child, Child::Item(_)) || !out.contains(&child) {
            out.push(child);
        }
    }
    out
}

/// The submenu at `path`, made (with its English title kept for language changes) when it is new.
fn submenu(
    menus: &mut Vec<(Vec<String>, Submenu)>,
    titles: &mut Vec<(String, Submenu)>,
    path: &[String],
    language: filmcraft_ui_egui::i18n::Language,
) -> Option<Submenu> {
    if let Some((_, s)) = menus.iter().find(|(p, _)| p.as_slice() == path) {
        return Some(s.clone());
    }
    let name = path.last()?;
    let s = Submenu::new(language.tr(name), true);
    titles.push((name.clone(), s.clone()));
    menus.push((path.to_vec(), s.clone()));
    Some(s)
}

/// Swap only Edit while a native color window owns keyboard focus. Native predefined
/// actions go to AppKit's first responder, rather than FilmCraft's timeline inbox.
pub type NativeTextMenu = Rc<dyn Fn(bool) -> Result<(), String>>;

pub fn install(app: &FilmcraftApp, ctx: egui::Context) -> (Receiver<String>, MenuUpdater, NativeTextMenu) {
    let items = menu_items(app);
    // each native item with the menu entry it currently shows, so updates touch only what changed
    let mut native: Vec<(Item, MenuItem)> = Vec::new();
    let mut titles: Vec<(String, Submenu)> = Vec::new();
    let bar = Menu::new();
    let app_menu = Submenu::new("FilmCraft", true);
    let [settings_label, hide_label, hide_others_label, quit_label] = NATIVE_APP_MENU;
    // FilmCraft ▸ Settings ▸ <category> (Premiere's app-menu layout; General is Cmd+,)
    let settings = Submenu::new(app.ui.language.tr(settings_label), true);
    titles.push((settings_label.into(), settings.clone()));
    for it in items.iter().filter(|i| i.id.starts_with("app.settings.")) {
        let label = it.label.trim_end_matches('…').to_string();
        let mi = MenuItem::with_id(it.id.clone(), label, it.enabled, it.shortcut.as_deref().and_then(accel));
        native.push((it.clone(), mi.clone()));
        let _ = settings.append(&mi);
    }
    // About and Discord repeat Help menu commands: same translated labels, updated with them
    let label = |id: &str, english: &str| items.iter().find(|i| i.id == id).map_or_else(|| english.to_string(), |i| i.label.clone());
    let about = MenuItem::with_id("app.about", label("app.about", "About FilmCraft"), true, None);
    let discord = MenuItem::with_id("help.discord", label("help.discord", "Join the ArtCraft Discord…"), true, None);
    for (id, mi) in [("app.about", &about), ("help.discord", &discord)] {
        if let Some(it) = items.iter().find(|i| i.id == id) {
            // recorded as built (enabled, no shortcut), so the first update applies the real state
            native.push((Item { enabled: true, shortcut: None, ..it.clone() }, mi.clone()));
        }
    }
    // the predefined items keep their native actions; our text lets them follow the language
    let predefined = [
        (hide_label, PredefinedMenuItem::hide(Some(app.ui.language.tr(hide_label)))),
        (hide_others_label, PredefinedMenuItem::hide_others(Some(app.ui.language.tr(hide_others_label)))),
    ];
    let [(_, hide), (_, hide_others)] = &predefined;
    // Quit is ours, not the predefined item: that one calls `terminate:` and skips the unsaved
    // changes prompt (#1943); the `app.quit` command closes the window through it
    let (quit_id, quit_accel) = quit_item(app);
    let quit = MenuItem::with_id(quit_id, app.ui.language.tr(quit_label), true, quit_accel);
    let _ = app_menu.append_items(&[
        &about,
        &discord,
        &PredefinedMenuItem::separator(),
        &settings,
        &PredefinedMenuItem::separator(),
        hide,
        hide_others,
        &PredefinedMenuItem::separator(),
        &quit,
    ]);
    let _ = bar.append(&app_menu);
    let mut edit_menu = None;
    // every submenu of the menu bar by its path (the top menus too), and the item each command
    // shows there: what a later change of entries rebuilds (#6225)
    let mut menus: Vec<(Vec<String>, Submenu)> = Vec::new();
    let mut bar_items: Vec<(String, MenuItem)> = Vec::new();
    for top in MENUS {
        let sub = Submenu::new(app.ui.language.tr(top), true);
        titles.push((top.into(), sub.clone()));
        menus.push((vec![top.to_string()], sub.clone()));
        let mine: Vec<&Item> = items.iter().filter(|i| i.path.first().map(String::as_str) == Some(top) && !i.id.starts_with("app.settings.")).collect();
        // submenus by path prefix (e.g. Clip ▸ Video Options ▸ Time Interpolation), created where
        // their first item appears
        for it in mine {
            let mi = MenuItem::with_id(it.id.clone(), &it.label, it.enabled, it.shortcut.as_deref().and_then(accel));
            native.push(((*it).clone(), mi.clone()));
            bar_items.push((it.id.clone(), mi.clone()));
            let mut parent = sub.clone();
            for depth in 1..it.path.len() {
                let (Some(key), Some(name)) = (it.path.get(..=depth), it.path.get(depth)) else { break };
                parent = match menus.iter().find(|(k, _)| k.as_slice() == key) {
                    Some((_, s)) => s.clone(),
                    None => {
                        let s = Submenu::new(app.ui.language.tr(name), true);
                        titles.push((name.clone(), s.clone()));
                        let _ = parent.append(&s);
                        menus.push((key.to_vec(), s.clone()));
                        s
                    }
                };
            }
            let _ = parent.append(&mi);
        }
        if top == "Edit" {
            edit_menu = Some(sub.clone());
        }
        let _ = bar.append(&sub);
    }
    // the entries each submenu was built with
    let mut layout: Vec<(Vec<String>, Vec<Child>)> = menu_paths(&items).into_iter().map(|path| (path.clone(), children(&items, &path))).collect();
    let native_edit = Submenu::new(app.ui.language.tr("Edit"), true);
    let text_items = [
        ("Undo", PredefinedMenuItem::undo(Some(app.ui.language.tr("Undo")))),
        ("Redo", PredefinedMenuItem::redo(Some(app.ui.language.tr("Redo")))),
        ("Cut", PredefinedMenuItem::cut(Some(app.ui.language.tr("Cut")))),
        ("Copy", PredefinedMenuItem::copy(Some(app.ui.language.tr("Copy")))),
        ("Paste", PredefinedMenuItem::paste(Some(app.ui.language.tr("Paste")))),
        ("Delete", PredefinedMenuItem::delete(Some(app.ui.language.tr("Delete")))),
        ("Select All", PredefinedMenuItem::select_all(Some(app.ui.language.tr("Select All")))),
    ];
    for (_, item) in &text_items {
        let _ = native_edit.append(item);
    }
    let menu_bar = bar.clone();
    let color_edit = native_edit.clone();
    let native_shown = Cell::new(false);
    let text_menu: NativeTextMenu = Rc::new(move |use_native| {
        if use_native == native_shown.get() {
            return Ok(());
        }
        let regular = edit_menu.as_ref().ok_or("FilmCraft Edit menu is unavailable")?;
        let index = MENUS.iter().position(|top| *top == "Edit").ok_or("FilmCraft Edit menu is unavailable")? + 1;
        let (old, new) = if use_native { (regular, &color_edit) } else { (&color_edit, regular) };
        menu_bar.insert(new, index).map_err(|e| e.to_string())?;
        if let Err(error) = menu_bar.remove(old) {
            let _ = menu_bar.remove(new);
            return Err(error.to_string());
        }
        native_shown.set(use_native);
        Ok(())
    });
    bar.init_for_nsapp();
    if let Some(help) = bar.items().last().and_then(|i| i.as_submenu().cloned()) {
        help.set_as_help_menu_for_nsapp();
    }
    Box::leak(Box::new(bar));
    let (tx, rx) = channel();
    std::thread::spawn(move || {
        while let Ok(ev) = MenuEvent::receiver().recv() {
            if tx.send(ev.id().0.clone()).is_err() {
                break;
            }
            ctx.request_repaint();
        }
    });
    let mut shown_language = app.ui.language;
    let update: MenuUpdater = Box::new(move |items: &[Item]| {
        let checked = |id: &str| items.iter().any(|it| it.id == id && it.checked == Some(true));
        let language = if checked("app.language.japanese") {
            filmcraft_ui_egui::i18n::Language::Ja
        } else if checked("app.language.spanish") {
            filmcraft_ui_egui::i18n::Language::Es
        } else if checked("app.language.portuguese") {
            filmcraft_ui_egui::i18n::Language::PtBr
        } else if checked("app.language.ukrainian") {
            filmcraft_ui_egui::i18n::Language::Uk
        } else if checked("app.language.chinese") {
            filmcraft_ui_egui::i18n::Language::ZhCn
        } else if checked("app.language.german") {
            filmcraft_ui_egui::i18n::Language::De
        } else if checked("app.language.russian") {
            filmcraft_ui_egui::i18n::Language::Ru
        } else if checked("app.language.french") {
            filmcraft_ui_egui::i18n::Language::Fr
        } else if checked("app.language.indonesian") {
            filmcraft_ui_egui::i18n::Language::Id
        } else if checked("app.language.italian") {
            filmcraft_ui_egui::i18n::Language::It
        } else if checked("app.language.bosnian") {
            filmcraft_ui_egui::i18n::Language::Bs
        } else if checked("app.language.korean") {
            filmcraft_ui_egui::i18n::Language::Ko
        } else {
            filmcraft_ui_egui::i18n::Language::En
        };
        if language != shown_language {
            shown_language = language;
            for (title, submenu) in &titles {
                submenu.set_text(language.tr(title));
            }
        }
        native_edit.set_text(language.tr("Edit"));
        for (label, item) in &text_items {
            item.set_text(language.tr(label));
        }
        for (label, item) in &predefined {
            item.set_text(language.tr(label));
        }
        quit.set_text(language.tr(quit_label));
        // Items that came or went since the bar was built (#6225: a workspace saved with Save as
        // New only showed after a restart): each submenu whose entries changed is emptied and
        // filled again in the menu tree's order, with new items made for new commands.
        for path in menu_paths(items) {
            let kids = children(items, &path);
            if layout.iter().any(|(p, k)| *p == path && *k == kids) {
                continue;
            }
            let Some(sub) = submenu(&mut menus, &mut titles, &path, language) else { continue };
            for _ in 0..MAX_SUBMENU_ENTRIES {
                if sub.remove_at(0).is_none() {
                    break;
                }
            }
            for kid in &kids {
                match kid {
                    Child::Item(id) => {
                        let Some(it) = items.iter().find(|i| i.id == *id) else { continue };
                        let mi = match bar_items.iter().find(|(known, _)| known == id) {
                            Some((_, mi)) => mi.clone(),
                            None => {
                                let mi = MenuItem::with_id(it.id.clone(), &it.label, it.enabled, it.shortcut.as_deref().and_then(accel));
                                native.push((it.clone(), mi.clone()));
                                bar_items.push((it.id.clone(), mi.clone()));
                                mi
                            }
                        };
                        let _ = sub.append(&mi);
                    }
                    Child::Menu(name) => {
                        let mut inner = path.clone();
                        inner.push(name.clone());
                        if let Some(s) = submenu(&mut menus, &mut titles, &inner, language) {
                            let _ = sub.append(&s);
                        }
                    }
                }
            }
            layout.retain(|(p, _)| *p != path);
            layout.push((path, kids));
        }
        // what left the menu tree is no longer updated
        bar_items.retain(|(id, _)| items.iter().any(|i| i.id == *id));
        native.retain(|(shown, _)| items.iter().any(|i| i.id == shown.id));
        for (shown, mi) in &mut native {
            let Some(it) = items.iter().find(|i| i.id == shown.id) else { continue };
            if it.label != shown.label {
                // Settings entries drop the trailing ellipsis, as when the menu was built
                mi.set_text(if it.id.starts_with("app.settings.") { it.label.trim_end_matches('…') } else { &it.label });
            }
            if it.shortcut != shown.shortcut {
                let _ = mi.set_accelerator(it.shortcut.as_deref().and_then(accel));
            }
            if it.enabled != shown.enabled {
                mi.set_enabled(it.enabled);
            }
            *shown = it.clone();
        }
    });
    (rx, update, text_menu)
}

#[cfg(test)]
mod tests {
    use super::*;
    use filmcraft_engine::Session;

    /// Upstream #6225 (9323ff4bd): saving workspaces changes what Window ▸ Workspaces holds, which
    /// is what makes the native bar rebuild that submenu (it used to update only the items it was
    /// built with, so a saved workspace showed only after a restart); other submenus keep theirs.
    #[test]
    fn saved_workspaces_change_only_the_workspaces_submenu() {
        let ctx = egui::Context::default();
        let mut app = FilmcraftApp::new(Session::default());
        let before = filmcraft_ui_egui::menus::menu_items(&app);
        let paths = menu_paths(&before);
        let window = vec!["Window".to_string()];
        let workspaces = vec!["Window".to_string(), "Workspaces".to_string()];
        let (window_at, workspaces_at) = (paths.iter().position(|p| *p == window), paths.iter().position(|p| *p == workspaces));
        assert!(window_at.is_some() && workspaces_at.is_some() && window_at < workspaces_at, "a menu comes before its submenus");
        assert!(children(&before, &window).contains(&Child::Menu("Workspaces".into())));
        for name in ["Interviews", "Reels"] {
            filmcraft_ui_egui::menus::invoke(&mut app, &ctx, "window.workspace.saveAs", serde_json::json!({"name": name})).unwrap();
        }
        let after = filmcraft_ui_egui::menus::menu_items(&app);
        let (old, new) = (children(&before, &workspaces), children(&after, &workspaces));
        assert_ne!(old, new, "the Workspaces submenu changed");
        for id in ["window.workspace.interviews", "window.workspace.reels"] {
            assert!(new.contains(&Child::Item(id.into())), "{id} in {new:?}");
            assert!(!old.contains(&Child::Item(id.into())));
        }
        for path in paths.iter().filter(|p| **p != workspaces) {
            assert_eq!(children(&before, path), children(&after, path), "{path:?} kept its entries");
        }
        // a saved workspace picked from the rebuilt menu switches to it
        filmcraft_ui_egui::menus::invoke(&mut app, &ctx, "window.workspace.interviews", serde_json::json!({})).unwrap();
        assert_eq!(app.ui.workspace, "Interviews");
    }

    /// The App menu's Settings entries are not part of the menu bar's menus.
    #[test]
    fn settings_entries_stay_out_of_the_menu_bar_layout() {
        let app = FilmcraftApp::new(Session::default());
        let items = filmcraft_ui_egui::menus::menu_items(&app);
        for path in menu_paths(&items) {
            for kid in children(&items, &path) {
                assert!(!matches!(&kid, Child::Item(id) if id.starts_with("app.settings.")), "{path:?}: {kid:?}");
            }
        }
    }

    /// #1943: Cmd+Q must reach the `app.quit` command, which closes the window through the unsaved
    /// changes prompt, instead of the predefined Quit item's `terminate:`.
    #[test]
    fn quit_item_runs_the_app_quit_command_on_cmd_q() {
        let app = FilmcraftApp::new(Session::default());
        let (id, accelerator) = quit_item(&app);
        assert_eq!(id, "app.quit");
        assert_eq!(accelerator, accel("Cmd+Q"));
        assert!(accelerator.is_some(), "Cmd+Q is a native key equivalent");
    }
}
