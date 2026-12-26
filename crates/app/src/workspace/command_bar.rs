//! User commands placed between the title and tab rows.
use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};
use std::rc::Rc;

use super::sidebar::SidebarAction;
use super::{DraggedTab, Workspace};
use crate::assets::Icon;
use crate::components::{IconButton, IconButtonSize};
use crate::explorer::DraggedFiles;
use crate::settings::{CommandBarItem, CommandKind, SettingsStore};
mod editor;
use crate::settings::CommandIcon;
pub(super) use editor::Editor;
use std::sync::Arc;
pub(super) type IconCache =
    RefCell<std::collections::HashMap<CommandIcon, Option<Arc<gpui::RenderImage>>>>;
// Keep file metadata here, but let the shared media store own the decoded images.
pub(super) type FileCache = RefCell<std::collections::HashMap<PathBuf, FileInfo>>;

pub(super) struct FileInfo {
    entry: Option<arke_core::Entry>,
    checked: Option<std::time::Instant>,
    loading: bool,
}

fn read_icon(icon: &CommandIcon) -> Option<Arc<gpui::RenderImage>> {
    let ext = icon.path.extension()?.to_str()?.to_ascii_lowercase();
    #[cfg(windows)]
    if matches!(ext.as_str(), "dll" | "exe" | "icl" | "cpl" | "mun" | "ico") {
        if let Some(image) =
            arke_platform::windows::icons::resource_icon(&icon.path, icon.index, 48)
        {
            return crate::media::to_render_image(image);
        }
    }
    if !matches!(
        ext.as_str(),
        "png" | "jpg" | "jpeg" | "ico" | "bmp" | "gif" | "webp"
    ) {
        return None;
    }
    if icon.path.metadata().ok()?.len() > 32 * 1024 * 1024 {
        return None;
    }
    let bytes = std::fs::read(&icon.path).ok()?;
    crate::media::to_render_image(arke_core::thumbs::decode_thumbnail(&bytes, 48).ok()?)
}

impl Workspace {
    pub(super) fn command_file_icon(
        &self,
        path: &Path,
        cx: &mut Context<Self>,
    ) -> Option<Arc<gpui::RenderImage>> {
        if !path.is_absolute() {
            return None;
        }
        let media = self.active_view().read(cx).media.clone();
        if !media.update(cx, |store, _| store.media_allowed(path)) {
            return None;
        }
        let mut files = self.command_files.borrow_mut();
        let info = files.entry(path.to_path_buf()).or_insert_with(|| FileInfo {
            entry: None,
            checked: None,
            loading: false,
        });
        let refresh = !info.loading
            && info
                .checked
                .is_none_or(|time| time.elapsed().as_secs() >= 30);
        let entry = info.entry.clone();
        if refresh {
            info.loading = true;
        }
        drop(files);
        if refresh {
            let path = path.to_path_buf();
            let fs = self.services.fs.clone();
            let task = cx.background_executor().spawn(async move {
                let entry = fs.stat(&path).ok();
                (path, entry)
            });
            cx.spawn(async move |this, cx| {
                let (path, entry) = task.await;
                let _ = this.update(cx, |this, cx| {
                    this.command_files.borrow_mut().insert(
                        path,
                        FileInfo {
                            entry,
                            checked: Some(std::time::Instant::now()),
                            loading: false,
                        },
                    );
                    if let Some(editor) = &this.command_editor {
                        App::notify(cx, editor.entity_id());
                    }
                    cx.notify();
                });
            })
            .detach();
        }
        let entry = entry?;
        let px = self.sidebar.read(cx).favorite_icon_px(theme::icon());
        let thumbnail = (!entry.extension().eq_ignore_ascii_case("lnk")).then_some(px.max(64));
        let key =
            crate::media::MediaKey::at(path.to_path_buf(), &entry, thumbnail)?.with_icon_px(px);
        let owner = cx.entity_id();
        media.update(cx, |store, cx| {
            store.want_side(owner, vec![key.clone()], cx);
            store.get_or_nearby(&key)
        })
    }

    pub(super) fn command_icon_image(
        &self,
        icon: &CommandIcon,
        cx: &mut Context<Self>,
    ) -> Option<Arc<gpui::RenderImage>> {
        if let Some(value) = self.command_icons.borrow().get(icon) {
            return value.clone();
        }
        self.command_icons.borrow_mut().insert(icon.clone(), None);
        let icon = icon.clone();
        let requested = icon.clone();
        let task = cx
            .background_executor()
            .spawn(async move { read_icon(&requested) });
        cx.spawn(async move |this, cx| {
            let image = task.await;
            let _ = this.update(cx, |this, cx| {
                this.command_icons.borrow_mut().insert(icon, image);
                cx.notify();
            });
        })
        .detach();
        None
    }
}
use crate::theme;
use crate::theme::UiFont as _;
use gpui::{
    AnyElement, App, Bounds, ClickEvent, Context, DragMoveEvent, ExternalPaths, MouseButton,
    MouseDownEvent, Pixels, Point, Render, Window, canvas, div, fill, point, prelude::*, px, size,
};

#[derive(Clone)]
pub(super) struct DraggedCommand {
    pub(super) index: usize,
    pub(super) child: Option<usize>,
    snapshot: Rc<Vec<CommandBarItem>>,
    pub(super) valid: Rc<Cell<bool>>,
    label: String,
    path: PathBuf,
    folder: bool,
    root: Option<crate::assets::Icon>,
    glyph: Option<Icon>,
    pub(super) custom: Option<std::sync::Arc<gpui::RenderImage>>,
}

impl Render for DraggedCommand {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let valid = Rc::clone(&self.valid);
        div()
            .h(theme::h_row())
            .px(theme::s_8())
            .flex()
            .items_center()
            .gap(theme::s_8())
            .rounded(theme::r_8())
            .bg(theme::overlay())
            .shadow(theme::elev_float())
            .ui_font()
            .text_size(theme::fs_14())
            .text_color(theme::text())
            .child(command_icon(
                &self.path,
                self.folder,
                self.root,
                self.glyph,
                self.custom.clone(),
            ))
            .child(self.label.clone())
            .child(
                canvas(
                    |_, _, _| {},
                    move |bounds, (), window, cx| {
                        if !valid.replace(false) {
                            let _ = window.paint_svg(
                                bounds,
                                crate::assets::Icon::Close.path().into(),
                                None,
                                gpui::TransformationMatrix::unit(),
                                theme::danger().into(),
                                cx,
                            );
                        }
                    },
                )
                .size(theme::icon_sm()),
            )
    }
}

#[derive(Clone, Copy)]
enum Destination {
    Insert(usize),
    Child(usize),
}

type ButtonBounds = (Bounds<Pixels>, bool);

// Measure full rows first. Only the last overflowing row pays for the chevron.
fn layout(
    buttons: &[ButtonBounds],
    width: Pixels,
    gap: Pixels,
    more: Pixels,
    single: bool,
) -> (Option<usize>, usize) {
    let fit = |start: usize, limit: Pixels| {
        let mut used = px(0.);
        let mut end = start;
        for (b, _) in &buttons[start..] {
            used += b.size.width;
            if used > limit {
                break;
            }
            end += 1;
            used += gap;
        }
        end
    };
    let first = fit(0, width);
    if first == buttons.len() {
        return (None, first);
    }
    let split = (!single && first > 0 && buttons[first].0.size.width <= width).then_some(first);
    let start = split.unwrap_or(0);
    if split.is_some() && fit(start, width) == buttons.len() {
        return (split, buttons.len());
    }
    (split, fit(start, width - more - gap))
}

fn destination(
    items: &[CommandBarItem],
    buttons: &[ButtonBounds],
    drag: &DraggedCommand,
    at: Point<Pixels>,
) -> Option<Destination> {
    let from = drag.index;
    if items != drag.snapshot.as_slice() {
        return None;
    }
    let parent = items.get(from)?;
    let source = match drag.child {
        Some(child) => parent.children.get(child)?,
        None => parent,
    };
    let top = drag.child.is_none();
    if source.path != drag.path {
        return None;
    }
    let split = buttons
        .windows(2)
        .position(|pair| pair[1].0.top() > pair[0].0.top())
        .map(|i| i + 1);
    let (start, end) = match split {
        Some(i) if at.y >= (buttons[i - 1].0.bottom() + buttons[i].0.top()) / 2. => {
            (i, buttons.len())
        }
        Some(i) => (0, i),
        None => (0, buttons.len()),
    };
    for (ix, &(bounds, folder)) in buttons.iter().enumerate().take(end).skip(start) {
        if bounds.contains(&at) {
            if top && ix == from {
                return None;
            }
            let middle = (at.x - bounds.center().x).abs() < bounds.size.width / 4.;
            if folder && middle && !source.group() && source.children.is_empty() {
                return (ix != from && items[ix].group()).then_some(Destination::Child(ix));
            }
        }
        if at.x < bounds.center().x {
            return (!top || (ix != from && ix != from + 1)).then_some(Destination::Insert(ix));
        }
    }
    (!top || (from != end && from + 1 != end)).then_some(Destination::Insert(end))
}

fn move_command(items: &mut Vec<CommandBarItem>, drag: &DraggedCommand, target: Destination) {
    let from = drag.index;
    let moved = match drag.child {
        Some(child) => items[from].children.remove(child),
        None => items.remove(from),
    };
    let adjusted = |slot| slot - usize::from(drag.child.is_none() && from < slot);
    match target {
        Destination::Insert(slot) => items.insert(adjusted(slot), moved),
        Destination::Child(ix) => items[adjusted(ix)].children.push(moved),
    }
}

fn paint_target(
    target: Destination,
    buttons: &[ButtonBounds],
    bar: Bounds<Pixels>,
    window: &mut Window,
) {
    if buttons.is_empty() {
        window.paint_quad(fill(
            Bounds::new(
                point(bar.left() + theme::s_4(), bar.top()),
                size(px(2.), bar.size.height),
            ),
            theme::signal(),
        ));
        return;
    }
    let row = match target {
        Destination::Insert(i) => buttons[i.min(buttons.len() - 1)].0,
        Destination::Child(i) => buttons[i].0,
    };
    let x = match target {
        Destination::Child(ix) => {
            let bounds = buttons[ix].0;
            window.paint_quad(fill(
                Bounds::new(
                    point(bounds.left(), bounds.bottom() - px(2.)),
                    size(bounds.size.width, px(2.)),
                ),
                theme::signal(),
            ));
            return;
        }
        Destination::Insert(0) => buttons[0].0.left() - theme::s_2(),
        Destination::Insert(ix) if ix == buttons.len() => buttons[ix - 1].0.right() + theme::s_2(),
        Destination::Insert(ix) if buttons[ix - 1].0.top() != row.top() => {
            let prev = buttons[ix - 1].0;
            if window.mouse_position().y < (prev.bottom() + row.top()) / 2. {
                window.paint_quad(fill(
                    Bounds::new(
                        point(prev.right() + theme::s_2(), prev.top()),
                        size(px(2.), prev.size.height),
                    ),
                    theme::signal(),
                ));
                return;
            }
            row.left() - theme::s_2()
        }
        Destination::Insert(ix) => (buttons[ix - 1].0.right() + buttons[ix].0.left()) / 2.,
    };

    window.paint_quad(fill(
        Bounds::new(point(x - px(1.), row.top()), size(px(2.), row.size.height)),
        theme::signal(),
    ));
}

pub(super) fn command_icon(
    path: &Path,
    folder: bool,
    root: Option<crate::assets::Icon>,
    glyph: Option<Icon>,
    custom: Option<std::sync::Arc<gpui::RenderImage>>,
) -> AnyElement {
    if let Some(glyph) = glyph {
        return gpui::svg()
            .path(glyph.path())
            .size(theme::icon())
            .flex_none()
            .text_color(theme::text())
            .into_any_element();
    }
    if folder || custom.is_some() {
        super::sidebar::Sidebar::tab_folder_icon(custom, || match root {
            Some(icon) => {
                crate::assets::place_visual(path, icon, theme::icon(), theme::text_muted())
            }
            None => super::sidebar::folder_or_root(None),
        })
    } else {
        crate::explorer::path_icon(path, theme::icon())
    }
}

impl CommandBarItem {
    pub(super) fn builtin_icon(&self) -> Option<Icon> {
        let name = self.glyph.as_deref()?;
        crate::workspace_icon::GLYPHS
            .iter()
            .find_map(|&(key, icon)| (key == name).then_some(icon))
    }

    pub(super) fn folder(&self) -> bool {
        match self.kind {
            CommandKind::Legacy => self.path.is_dir(),
            CommandKind::File => false,
            CommandKind::Folder | CommandKind::Group => true,
        }
    }

    pub(super) fn group(&self) -> bool {
        self.kind == CommandKind::Group
    }

    fn label(&self) -> String {
        if !self.name.is_empty() {
            return self.name.clone();
        }
        if self.group() {
            return "空文件夹".into();
        }
        if !self.show_extension
            && !self.folder()
            && let Some(stem) = self.path.file_stem()
        {
            return stem.to_string_lossy().into_owned();
        }
        self.path
            .file_name()
            .unwrap_or(self.path.as_os_str())
            .to_string_lossy()
            .into_owned()
    }
}

fn item(path: PathBuf) -> CommandBarItem {
    let folder = path.is_dir();
    let mut entry = CommandBarItem {
        kind: if folder {
            CommandKind::Folder
        } else {
            CommandKind::File
        },
        path,
        ..Default::default()
    };
    if folder {
        entry.name = entry.label();
    }
    entry
}

fn add(parent: Option<usize>, paths: Vec<PathBuf>, cx: &mut App) {
    SettingsStore::global(cx).update(cx, |store, cx| {
        store.update(
            move |s| {
                let list = match parent {
                    Some(i) => match s.command_bar.get_mut(i) {
                        Some(p) if p.group() => &mut p.children,
                        _ => return,
                    },
                    None => &mut s.command_bar,
                };
                for path in paths {
                    list.push(item(path));
                }
            },
            cx,
        )
    });
}

pub(super) fn external_drop_effect(event: &DragMoveEvent<ExternalPaths>, cx: &App, accepted: bool) {
    if event.bounds.contains(&event.event.position) {
        let valid = accepted && !event.drag(cx).paths().is_empty();
        crate::platform::sys::show_drop_effect(valid.then_some(crate::platform::DropEffect::Copy));
    }
}

pub(super) fn add_external(
    this: &mut Workspace,
    parent: Option<usize>,
    drag: &ExternalPaths,
    cx: &mut Context<Workspace>,
) {
    let paths = drag
        .paths()
        .iter()
        .filter(|path| path.is_file() || path.is_dir())
        .cloned()
        .collect();
    add_drag(this, parent, paths, cx);
    cx.stop_propagation();
}

fn add_drag(
    this: &mut Workspace,
    parent: Option<usize>,
    paths: Vec<PathBuf>,
    cx: &mut Context<Workspace>,
) {
    let settings = &SettingsStore::global(cx).read(cx).settings;
    if settings.command_bar_locked
        || paths.is_empty()
        || parent.is_some_and(|i| {
            !settings
                .command_bar
                .get(i)
                .is_some_and(CommandBarItem::group)
        })
    {
        return;
    }
    add(parent, paths, cx);
    let now = std::time::Instant::now();
    this.command_success = Some(now);
    cx.notify();
    cx.spawn(async move |this, cx| {
        cx.background_executor()
            .timer(std::time::Duration::from_millis(850))
            .await;
        let _ = this.update(cx, |this, cx| {
            if this.command_success == Some(now) {
                this.command_success = None;
                cx.notify();
            }
        });
    })
    .detach();
}

fn feedback(style: gpui::StyleRefinement, valid: bool, folder: bool) -> gpui::StyleRefinement {
    if !valid {
        style
            .bg(theme::danger_wash(true))
            .border_1()
            .border_color(theme::danger())
    } else if folder {
        style
            .bg(theme::signal_wash())
            .border_2()
            .border_color(theme::signal())
    } else {
        style
            .bg(theme::signal_tint())
            .border_1()
            .border_color(theme::signal())
    }
}

pub(super) fn child_drag(
    action: &SidebarAction,
    items: &Rc<Vec<CommandBarItem>>,
    places: &[crate::shell::Place],
) -> Option<DraggedCommand> {
    let SidebarAction::CommandBarOpen(path, folder, index, Some(child)) = action else {
        return None;
    };
    let entry = items.get(*index)?.children.get(*child)?;
    if entry.path != *path {
        return None;
    }
    Some(DraggedCommand {
        index: *index,
        child: Some(*child),
        snapshot: Rc::clone(items),
        valid: Rc::new(Cell::new(false)),
        label: entry.label(),
        path: path.clone(),
        folder: *folder,
        glyph: entry.builtin_icon(),
        custom: None,
        root: folder
            .then(|| super::sidebar::root_icon(path, places))
            .flatten(),
    })
}

fn child_rows(
    index: usize,
    children: &[CommandBarItem],
) -> Vec<(gpui::SharedString, SidebarAction)> {
    children
        .iter()
        .enumerate()
        .map(|(child, entry)| {
            (
                entry.label().into(),
                SidebarAction::CommandBarOpen(
                    entry.path.clone(),
                    entry.folder(),
                    index,
                    Some(child),
                ),
            )
        })
        .collect()
}

impl Workspace {
    pub(super) fn reorder_command_child(
        &mut self,
        moving: &DraggedCommand,
        parent: usize,
        slot: usize,
        cx: &mut Context<Self>,
    ) {
        let Some(from) = moving.child else {
            return;
        };
        let settings = &SettingsStore::global(cx).read(cx).settings;
        if settings.command_bar_locked
            || moving.index != parent
            || settings.command_bar != *moving.snapshot
            || slot == from
            || slot == from + 1
            || slot > settings.command_bar[parent].children.len()
        {
            return;
        }
        let Some(at) = self.menu.as_ref().map(|menu| menu.position) else {
            return;
        };
        SettingsStore::global(cx).update(cx, |store, cx| {
            store.update(
                |s| {
                    let children = &mut s.command_bar[parent].children;
                    let item = children.remove(from);
                    children.insert(slot - usize::from(slot > from), item);
                },
                cx,
            );
        });
        let rows = child_rows(
            parent,
            &SettingsStore::global(cx).read(cx).settings.command_bar[parent].children,
        );
        self.open_sidebar_menu(at, rows, cx);
    }

    pub(super) fn command_folder_icons<'a>(
        &self,
        paths: impl Iterator<Item = &'a Path>,
        cx: &mut Context<Self>,
    ) -> std::vec::IntoIter<Option<std::sync::Arc<gpui::RenderImage>>> {
        let owner = cx.entity_id();
        self.sidebar
            .update(cx, |sidebar, cx| {
                sidebar.folder_icons(owner, paths, theme::icon(), cx)
            })
            .into_iter()
    }

    pub(super) fn open_command_children(
        &mut self,
        index: usize,
        path: &Path,
        cx: &mut Context<Self>,
    ) -> bool {
        let settings = &SettingsStore::global(cx).read(cx).settings;
        let Some(entry) = settings
            .command_bar
            .get(index)
            .filter(|entry| entry.path == path)
        else {
            return true;
        };
        if entry.children.is_empty() {
            return entry.group();
        }
        let rows = child_rows(index, &entry.children);
        self.open_sidebar_menu(self.command_overflow_anchor.get(), rows, cx);
        true
    }

    fn command_bar_drop(&mut self, parent: Option<usize>, _: &DraggedTab, cx: &mut Context<Self>) {
        if let Some(path) = self.dragged_tab_folder(cx) {
            add_drag(self, parent, vec![path], cx);
        }
        self.tab_drag.tab = None;
        cx.stop_propagation();
        cx.notify();
    }

    pub(super) fn render_command_bar(&self, cx: &mut Context<Self>) -> AnyElement {
        let entries = Rc::new(
            SettingsStore::global(cx)
                .read(cx)
                .settings
                .command_bar
                .clone(),
        );
        let visible = self.command_visible.get().min(entries.len());
        let locked = SettingsStore::global(cx)
            .read(cx)
            .settings
            .command_bar_locked;
        let single = SettingsStore::global(cx)
            .read(cx)
            .settings
            .single_line_command_bar;
        let split = self.command_break.get();
        let tab_valid = !locked && self.dragged_tab_folder(cx).is_some();
        let buttons = Rc::new(RefCell::new(Vec::with_capacity(entries.len())));
        let preview_bounds = Rc::clone(&buttons);
        let drop_bounds = Rc::clone(&buttons);
        let external_bounds = Rc::clone(&buttons);
        let entries_for_drop = Rc::clone(&entries);
        let marker = Rc::new(Cell::new(None));
        let preview = Rc::clone(&marker);
        let mut bar = div()
            .id("command-bar")
            .relative()
            .drag_over::<DraggedCommand>(move |style, drag, window, cx| {
                let settings = &SettingsStore::global(cx).read(cx).settings;
                let target = if settings.command_bar_locked {
                    None
                } else {
                    destination(
                        &settings.command_bar,
                        &preview_bounds.borrow()[..visible],
                        drag,
                        window.mouse_position(),
                    )
                };
                drag.valid.set(target.is_some());
                preview.set(target);
                style
            })
            .on_drop(cx.listener(move |this, drag: &DraggedCommand, window, cx| {
                let settings = &SettingsStore::global(cx).read(cx).settings;
                if settings.command_bar_locked {
                    return;
                }
                let Some(target) = destination(
                    &settings.command_bar,
                    &drop_bounds.borrow()[..visible],
                    drag,
                    window.mouse_position(),
                ) else {
                    return;
                };
                this.menu = None;
                cx.notify();
                SettingsStore::global(cx).update(cx, |store, cx| {
                    store.update(|s| move_command(&mut s.command_bar, drag, target), cx);
                });
            }))
            .flex()
            .flex_none()
            .flex_col()
            .px(theme::s_8())
            .h(theme::h_bar() * if split.is_some() { 2. } else { 1. })
            .w_full()
            .overflow_hidden()
            .drag_over::<DraggedTab>(move |s, _, _, _| feedback(s, tab_valid, false))
            .drag_over::<DraggedFiles>(move |s, drag, _, cx| {
                feedback(s, !locked && !drag.items(cx).is_empty(), false)
            })
            .on_drag_move(move |e: &DragMoveEvent<ExternalPaths>, _, cx| {
                if e.bounds.contains(&e.event.position) {
                    let blocked = external_bounds.borrow().iter().enumerate().any(
                        |(ix, (bounds, folder))| {
                            ix < visible
                                && *folder
                                && !entries_for_drop[ix].group()
                                && bounds.contains(&e.event.position)
                        },
                    );
                    external_drop_effect(e, cx, !locked && !blocked);
                    cx.stop_propagation();
                }
            })
            .drag_over::<ExternalPaths>(move |s, drag, _, _| {
                feedback(s, !locked && !drag.paths().is_empty(), false)
            })
            .on_drop(
                cx.listener(|this, drag: &DraggedTab, _, cx| this.command_bar_drop(None, drag, cx)),
            )
            .on_drop(cx.listener(|this, drag: &DraggedFiles, _, cx| {
                let paths = drag.items(cx).into_iter().map(|(p, _)| p).collect();
                add_drag(this, None, paths, cx);
                cx.stop_propagation();
            }))
            .on_drop(cx.listener(|this, drag: &ExternalPaths, _, cx| {
                add_external(this, None, drag, cx);
            }));
        let new_row = || {
            div()
                .flex()
                .flex_none()
                .w_full()
                .h(theme::h_bar())
                .items_center()
                .gap(theme::s_4())
        };
        let mut row = new_row();
        let controls = theme::h_ctl_xs() * 2. + theme::s_4() * 2.;
        let lock_label = if locked {
            "已锁定，点击解锁"
        } else {
            "未锁定，点击锁定"
        };
        let lock = IconButton::new(
            "command-lock",
            if locked { Icon::Lock } else { Icon::Unlock },
            lock_label,
        )
        .size(IconButtonSize::Compact)
        .selected(locked)
        .icon_color(if locked {
            theme::signal()
        } else {
            theme::text_muted()
        })
        .tooltip(super::tooltip(lock_label))
        .on_click(cx.listener(|_, _, _, cx| {
            SettingsStore::global(cx).update(cx, |store, cx| {
                store.update(|s| s.command_bar_locked = !s.command_bar_locked, cx);
            });
        }));
        let plus = IconButton::new("command-add", Icon::Plus, "创建按钮")
            .size(IconButtonSize::Compact)
            .icon_color(theme::text_subtle())
            .tooltip(super::tooltip("创建按钮"))
            .on_click(
                cx.listener(|this, _, window, cx| this.open_command_editor(None, None, window, cx)),
            );
        row = row.child(
            div()
                .id("command-controls")
                .flex_none()
                .w(controls - theme::s_4())
                .flex()
                .items_center()
                .gap(theme::s_4())
                .child(lock)
                .child(plus)
                .on_drag_move(|e: &DragMoveEvent<ExternalPaths>, _, cx| {
                    external_drop_effect(e, cx, false)
                })
                .on_drop(cx.listener(|_, _: &DraggedTab, _, cx| cx.stop_propagation()))
                .on_drop(cx.listener(|_, _: &DraggedFiles, _, cx| cx.stop_propagation()))
                .on_drop(cx.listener(|_, _: &ExternalPaths, _, cx| cx.stop_propagation()))
                .on_drop(cx.listener(|_, _: &DraggedCommand, _, cx| cx.stop_propagation())),
        );
        let folders: Vec<_> = entries.iter().map(CommandBarItem::folder).collect();
        let mut icons = self.command_folder_icons(
            entries.iter().zip(&folders).filter_map(|(entry, &folder)| {
                (folder && !entry.group()).then_some(entry.path.as_path())
            }),
            cx,
        );
        for (ix, entry) in entries.iter().enumerate() {
            if split == Some(ix) {
                bar = bar.child(row);
                row = new_row().pl(controls);
            }
            let path = entry.path.clone();
            let children = entry.children.clone();
            let group = entry.group();
            let folder = folders[ix];
            let label = if !folder {
                entry.label()
            } else if children.is_empty() || entry.name.is_empty() {
                entry.name.clone()
            } else {
                format!("{} ▾", entry.name)
            };
            let child_menu = children.clone();
            let bounds = Rc::new(Cell::new(None));
            let drawn = Rc::clone(&bounds);
            let anchor = Rc::clone(&bounds);
            let glyph = entry.builtin_icon();
            let custom = (folder && !group).then(|| icons.next().flatten()).flatten();
            let custom = if !folder && glyph.is_none() && entry.icon.is_none() {
                self.command_file_icon(&entry.path, cx)
            } else {
                custom
            };
            let custom = entry
                .icon
                .as_ref()
                .and_then(|icon| self.command_icon_image(icon, cx))
                .or(custom);
            let root = if folder && !group {
                super::sidebar::root_icon(&entry.path, &self.active_view().read(cx).places)
            } else {
                None
            };
            let drag_label = entry.label();
            let drag_path = entry.path.clone();
            let positions = Rc::clone(&buttons);
            let mut button = div()
                .id(("command-item", ix))
                .flex_none()
                .px(theme::s_8())
                .h(theme::h_ctl())
                .flex()
                .items_center()
                .gap(theme::s_4())
                .relative()
                .rounded(theme::r_8())
                .hover(|s| s.bg(theme::wash()))
                .child(command_icon(
                    &entry.path,
                    folder,
                    root,
                    glyph,
                    custom.clone(),
                ))
                .when(!label.is_empty(), |d| d.child(label))
                .tooltip(super::tooltip(entry.label()))
                .when(
                    group && entry.name.is_empty() && !children.is_empty(),
                    |d| d.child("▾"),
                )
                .child(
                    canvas(
                        move |bounds, _, _| {
                            drawn.set(Some(bounds));
                            let mut positions = positions.borrow_mut();
                            if ix == 0 {
                                positions.clear();
                            }
                            positions.push((bounds, folder));
                        },
                        |_, (), _, _| {},
                    )
                    .absolute()
                    .top_0()
                    .left_0()
                    .size_full(),
                )
                .on_mouse_down(
                    MouseButton::Right,
                    cx.listener(move |this, _: &MouseDownEvent, window, cx| {
                        cx.stop_propagation();
                        this.open_command_editor(Some(ix), None, window, cx);
                    }),
                )
                .on_click(cx.listener(move |this, e: &ClickEvent, window, cx| {
                    if child_menu.is_empty() {
                        if group {
                            return;
                        }
                        if folder {
                            this.open_folder_tab(path.clone(), this.tabs.len(), true, window, cx);
                        } else {
                            this.open_with_shell(path.clone(), cx);
                        }
                    } else {
                        let rows = child_rows(ix, &child_menu);
                        let at = anchor
                            .get()
                            .map(|b: gpui::Bounds<gpui::Pixels>| {
                                point(b.left() - theme::s_4(), b.bottom())
                            })
                            .unwrap_or(e.position());
                        this.open_sidebar_menu(at, rows, cx);
                    }
                }));
            if ix >= visible {
                row = row.child(button.invisible());
                continue;
            }
            if folder && !group {
                button = button
                    .drag_over::<DraggedTab>(|s, _, _, _| feedback(s, false, true))
                    .drag_over::<DraggedFiles>(|s, _, _, _| feedback(s, false, true))
                    .on_drag_move(|e: &DragMoveEvent<ExternalPaths>, _, cx| {
                        external_drop_effect(e, cx, false)
                    })
                    .drag_over::<ExternalPaths>(|s, _, _, _| feedback(s, false, true))
                    .on_drop(cx.listener(|_, _: &DraggedTab, _, cx| cx.stop_propagation()))
                    .on_drop(cx.listener(|_, _: &DraggedFiles, _, cx| cx.stop_propagation()))
                    .on_drop(cx.listener(|_, _: &ExternalPaths, _, cx| cx.stop_propagation()));
            }
            if group {
                button = button
                    .on_drag_move(|e: &DragMoveEvent<ExternalPaths>, _, cx| {
                        external_drop_effect(e, cx, true)
                    })
                    .drag_over::<DraggedTab>(move |s, _, _, _| feedback(s, tab_valid, true))
                    .drag_over::<DraggedFiles>(move |s, drag, _, cx| {
                        feedback(s, !locked && !drag.items(cx).is_empty(), true)
                    })
                    .drag_over::<ExternalPaths>(move |s, drag, _, _| {
                        feedback(s, !locked && !drag.paths().is_empty(), true)
                    })
                    .on_drop(cx.listener(move |this, drag: &DraggedTab, _, cx| {
                        this.command_bar_drop(Some(ix), drag, cx)
                    }))
                    .on_drop(cx.listener(move |this, drag: &DraggedFiles, _, cx| {
                        let paths = drag.items(cx).into_iter().map(|(p, _)| p).collect();
                        add_drag(this, Some(ix), paths, cx);
                        cx.stop_propagation();
                    }))
                    .on_drop(cx.listener(move |this, drag: &ExternalPaths, _, cx| {
                        add_external(this, Some(ix), drag, cx);
                    }));
            }
            if !locked {
                button = button.on_drag(
                    DraggedCommand {
                        index: ix,
                        child: None,
                        snapshot: Rc::clone(&entries),
                        valid: Rc::new(Cell::new(false)),
                        label: drag_label,
                        path: drag_path,
                        folder,
                        root,
                        glyph,
                        custom: custom.clone(),
                    },
                    |drag, _, _, cx| cx.new(|_| drag.clone()),
                );
            }
            row = row.child(button);
        }
        bar = bar.child(row);
        let more_width = theme::h_ctl();
        if visible < entries.len() {
            let anchor = Rc::clone(&self.command_overflow_anchor);
            bar = bar.child(
                div()
                    .id("command-overflow")
                    .absolute()
                    .right(theme::s_8())
                    .top(
                        (theme::h_bar() - theme::h_ctl()) / 2.
                            + if split.is_some() {
                                theme::h_bar()
                            } else {
                                px(0.)
                            },
                    )
                    .size(more_width)
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(theme::r_8())
                    .cursor_pointer()
                    .hover(|s| s.bg(theme::wash()))
                    .aria_label("更多命令")
                    .child(crate::assets::tinted(
                        crate::assets::Icon::More,
                        theme::icon(),
                        theme::text(),
                    ))
                    .child(
                        canvas(
                            move |bounds, _, _| {
                                anchor.set(point(bounds.left(), bounds.bottom()));
                            },
                            |_, (), _, _| {},
                        )
                        .absolute()
                        .top_0()
                        .left_0()
                        .size_full(),
                    )
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        let rows = entries
                            .iter()
                            .enumerate()
                            .skip(visible)
                            .map(|(ix, entry)| {
                                let label = if entry.children.is_empty() && !entry.group() {
                                    entry.label()
                                } else {
                                    format!("{}  ›", entry.label())
                                };
                                (
                                    label.into(),
                                    SidebarAction::CommandBarOpen(
                                        entry.path.clone(),
                                        entry.folder(),
                                        ix,
                                        None,
                                    ),
                                )
                            })
                            .collect();
                        this.open_sidebar_menu(this.command_overflow_anchor.get(), rows, cx);
                    })),
            );
        }
        if self.command_success.is_some() {
            bar = bar.child(
                div()
                    .absolute()
                    .top_0()
                    .right_0()
                    .rounded(theme::r_8())
                    .bg(gpui::rgb(0x16834a))
                    .text_color(gpui::rgb(0xffffff))
                    .px(theme::s_8())
                    .child("✓"),
            );
        }
        let row_break = Rc::clone(&self.command_break);
        let count = Rc::clone(&self.command_visible);
        let measured = Rc::clone(&buttons);
        bar.child(
            canvas(
                move |bounds, window, _| {
                    let measured = measured.borrow();
                    let (next, fit) = layout(
                        &measured,
                        bounds.size.width - theme::s_8() * 2. - controls,
                        theme::s_4(),
                        more_width,
                        single,
                    );
                    let changed = row_break.replace(next) != next;
                    if count.replace(fit) != fit || changed {
                        crate::redraw::after_this_frame(window);
                    }
                },
                move |bounds, (), window, _| {
                    if let Some(target) = marker.take() {
                        paint_target(target, &buttons.borrow()[..visible], bounds, window);
                    }
                },
            )
            .absolute()
            .top_0()
            .left_0()
            .size_full(),
        )
        .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn button(x: f32, y: f32) -> ButtonBounds {
        (
            Bounds::new(point(px(x), px(y)), size(px(40.), px(20.))),
            true,
        )
    }

    #[test]
    fn wraps_only_when_needed_and_reserves_more_on_last_row() {
        let buttons = [button(0., 0.); 5];
        let fit = |n, width, single| layout(&buttons[..n], px(width), px(4.), px(20.), single);
        assert_eq!(fit(0, 0., false), (None, 0));
        assert_eq!(fit(2, 84., false), (None, 2));
        assert_eq!(fit(3, 84., true), (None, 1));
        assert_eq!(fit(3, 84., false), (Some(2), 3));
        assert_eq!(fit(4, 84., false), (Some(2), 4));
        assert_eq!(fit(5, 84., false), (Some(2), 3));
        assert_eq!(fit(5, 216., false), (None, 5));
        assert_eq!(fit(5, 39., false), (None, 0));
    }

    #[test]
    fn hidden_child_targets_correct_row() {
        let mut items: Vec<_> = (0..5).map(|i| item(PathBuf::from(i.to_string()))).collect();
        items[0].kind = CommandKind::Group;
        items[2].kind = CommandKind::Group;
        items[4].children.push(item(PathBuf::from("child")));
        let items = Rc::new(items);
        let action = SidebarAction::CommandBarOpen(PathBuf::from("child"), false, 4, Some(0));
        let drag = child_drag(&action, &items, &[]).unwrap();
        let buttons = [button(0., 0.), button(44., 0.), button(0., 28.)];
        let at = |x, y| destination(&items, &buttons, &drag, point(px(x), px(y)));
        assert!(matches!(at(20., 10.), Some(Destination::Child(0))));
        assert!(matches!(at(20., 38.), Some(Destination::Child(2))));
        assert!(matches!(at(90., 10.), Some(Destination::Insert(2))));
        assert!(matches!(at(90., 38.), Some(Destination::Insert(3))));
    }
}
