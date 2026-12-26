use super::{CommandBarItem, CommandIcon, CommandKind, SettingsStore, Workspace};
use crate::components::{Button, ButtonVariant, Checkbox, Dialog, DialogWidth, field};
use crate::explorer::DraggedFiles;
use crate::text_input::{InputEvent, TextInput};
use crate::theme;
use crate::workspace_icon::{GLYPHS, glyph_label};
use gpui::{
    App, Context, Entity, ExternalPaths, FocusHandle, Focusable, PathPromptOptions, Render,
    Subscription, WeakEntity, Window, div, prelude::*,
};
use std::path::PathBuf;

impl Workspace {
    pub(in crate::workspace) fn open_command_editor(
        &mut self,
        index: Option<usize>,
        child: Option<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let settings = &SettingsStore::global(cx).read(cx).settings;
        if self.command_editor.is_some() || index.is_some_and(|i| i >= settings.command_bar.len()) {
            return;
        }
        let original = index.map(|i| (i, settings.command_bar[i].clone()));
        if child.is_some_and(|i| {
            original
                .as_ref()
                .is_none_or(|(_, item)| i >= item.children.len())
        }) {
            return;
        }
        self.menu = None;
        let owner = cx.weak_entity();
        let media = self.active_view().read(cx).media.clone();
        self.command_editor = Some(cx.new(|cx| Editor::new(owner, original, child, window, cx)));
        if let Some(editor) = &self.command_editor {
            editor.update(cx, |_, cx| {
                cx.observe(&media, |_, _, cx| cx.notify()).detach();
            });
        }
        cx.notify();
    }
}

pub(in crate::workspace) struct Editor {
    owner: WeakEntity<Workspace>,
    original: Option<(usize, CommandBarItem)>,
    draft: CommandBarItem,
    child: Option<usize>,
    deleted: bool,
    path: Entity<TextInput>,
    name: Entity<TextInput>,
    focus: FocusHandle,
    previous: Option<FocusHandle>,
    error: Option<&'static str>,
    preview: Option<(CommandIcon, Option<std::sync::Arc<gpui::RenderImage>>)>,
    show_glyphs: bool,
    list_scroll: gpui::ScrollHandle,
    list_scrollbar: crate::scrollbar::ScrollbarDrag,
    _events: Vec<Subscription>,
}

fn fresh() -> CommandBarItem {
    CommandBarItem {
        kind: CommandKind::File,
        ..Default::default()
    }
}

impl Editor {
    fn new(
        owner: WeakEntity<Workspace>,
        original: Option<(usize, CommandBarItem)>,
        child: Option<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let path = cx.new(|cx| TextInput::new("", cx).key_stop());
        let name = cx.new(|cx| TextInput::new("", cx).key_stop());
        let previous = window.focused(cx);
        let focus = cx.focus_handle();
        let mut events = Vec::new();
        for (input, is_path) in [(&path, true), (&name, false)] {
            events.push(cx.subscribe_in(
                input,
                window,
                move |this: &mut Self, _, event, window, cx| match event {
                    InputEvent::Cancel => this.close(window, cx),
                    InputEvent::Confirm => this.save(window, cx),
                    InputEvent::Changed => {
                        this.error = None;
                        if is_path && this.child.is_some() && this.draft.group() {
                            let text = this
                                .path
                                .read(cx)
                                .text()
                                .trim()
                                .trim_matches('"')
                                .to_owned();
                            if let Ok(metadata) = std::fs::metadata(&text) {
                                let kind = if metadata.is_dir() {
                                    Some(CommandKind::Folder)
                                } else if metadata.is_file() {
                                    Some(CommandKind::File)
                                } else {
                                    None
                                };
                                if let Some(kind) = kind {
                                    this.current_mut().kind = kind;
                                }
                            }
                        }
                        cx.notify();
                    }
                },
            ));
        }
        let draft = original
            .as_ref()
            .map_or_else(fresh, |(_, item)| item.clone());
        let mut editor = Self {
            owner,
            original,
            draft,
            child: None,
            deleted: false,
            path,
            name,
            focus,
            previous,
            error: None,
            preview: None,
            show_glyphs: false,
            list_scroll: gpui::ScrollHandle::new(),
            list_scrollbar: crate::scrollbar::ScrollbarDrag::default(),
            _events: events,
        };
        editor.select(child, window, cx);
        editor
    }

    fn current(&self) -> &CommandBarItem {
        let parent = &self.draft;
        self.child.map_or(parent, |ix| &parent.children[ix])
    }

    fn current_mut(&mut self) -> &mut CommandBarItem {
        let parent = &mut self.draft;
        match self.child {
            Some(ix) => &mut parent.children[ix],
            None => parent,
        }
    }

    fn sync(&mut self, cx: &App) {
        let path = PathBuf::from(self.path.read(cx).text().trim().trim_matches('"'));
        let name = self.name.read(cx).text().to_owned();
        let item = self.current_mut();
        if !item.group() {
            item.path = path;
        }
        item.name = name;
    }

    fn select(&mut self, child: Option<usize>, window: &mut Window, cx: &mut Context<Self>) {
        self.child = child;
        self.show_glyphs = false;
        let item = self.current();
        let path = item.path.to_string_lossy().into_owned();
        let name = item.name.clone();
        self.path.update(cx, |input, cx| input.set_text(path, cx));
        self.name.update(cx, |input, cx| input.set_text(name, cx));
        let input = if self.current().group() {
            &self.name
        } else {
            &self.path
        };
        window.focus(&input.read(cx).focus_handle(cx), cx);
        self.error = None;
        cx.notify();
    }

    fn change_kind(&mut self, kind: CommandKind, window: &mut Window, cx: &mut Context<Self>) {
        self.sync(cx);
        if self.child.is_some() && kind == CommandKind::Group {
            return;
        }
        if !self.current().children.is_empty() && kind != CommandKind::Group {
            return;
        }
        let item = self.current_mut();
        item.kind = kind;
        if item.group() {
            item.path.clear();
        }
        self.select(self.child, window, cx);
    }

    fn set_path(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        if self.current().group() {
            return;
        }
        self.current_mut().kind = if path.is_dir() {
            CommandKind::Folder
        } else {
            CommandKind::File
        };
        self.path.update(cx, |input, cx| {
            input.set_text(path.to_string_lossy().into_owned(), cx)
        });
        cx.notify();
    }

    fn pick(&mut self, icon: bool, cx: &mut Context<Self>) {
        let directories = !icon && self.current().folder();
        let selection = self.child;
        let receiver = cx.prompt_for_paths(PathPromptOptions {
            files: !directories,
            directories,
            multiple: false,
            prompt: None,
        });
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(paths))) = receiver.await else {
                return;
            };
            let Some(path) = paths.into_iter().next() else {
                return;
            };
            let _ = this.update(cx, |this, cx| {
                if selection != this.child {
                    return;
                }
                if icon {
                    this.set_icon(CommandIcon { path, index: 0 }, cx);
                    this.error = None;
                    cx.notify();
                } else {
                    this.set_path(path, cx);
                }
            });
        })
        .detach();
    }

    #[cfg(windows)]
    fn pick_resource(&mut self, window: &Window, cx: &mut Context<Self>) {
        use crate::shell::Shell as _;
        use std::os::windows::ffi::{OsStrExt, OsStringExt};
        use windows::Win32::{Foundation::HWND, UI::Shell::PickIconDlg};
        let mut icon = self
            .current()
            .icon
            .clone()
            .filter(|icon| {
                icon.path.extension().is_some_and(|ext| {
                    ["dll", "exe", "ico", "icl", "cpl", "mun"]
                        .iter()
                        .any(|e| ext.eq_ignore_ascii_case(e))
                })
            })
            .unwrap_or_else(|| CommandIcon {
                path: PathBuf::from(
                    std::env::var_os("SystemRoot").unwrap_or_else(|| "C:\\Windows".into()),
                )
                .join("System32")
                .join("shell32.dll"),
                index: 0,
            });
        let mut buffer = vec![0u16; 32768];
        for (out, ch) in buffer
            .iter_mut()
            .take(32767)
            .zip(icon.path.as_os_str().encode_wide())
        {
            *out = ch;
        }
        let owner =
            crate::explorer::Explorer::owner_from(window).map(|owner| HWND(owner.raw() as *mut _));
        // SAFETY: The live owner and both writable buffers outlive the synchronous dialog.
        if unsafe { PickIconDlg(owner, &mut buffer, Some(&raw mut icon.index)) } != 0 {
            let end = buffer.iter().position(|&c| c == 0).unwrap_or(buffer.len());
            icon.path = std::ffi::OsString::from_wide(&buffer[..end]).into();
            if let Some(path) = icon.path.to_str().filter(|path| path.contains('%')) {
                icon.path = crate::platform::SystemShell.expand_env(path).into();
            }
            self.set_icon(icon, cx);
            self.error = None;
            cx.notify();
        }
    }

    fn set_icon(&mut self, icon: CommandIcon, cx: &mut Context<Self>) {
        self.show_glyphs = false;
        self.current_mut().glyph = None;
        self.current_mut().icon = Some(icon.clone());
        self.preview = Some((icon.clone(), None));
        let task = cx.background_executor().spawn(async move {
            let image = super::read_icon(&icon);
            (icon, image)
        });
        cx.spawn(async move |this, cx| {
            let (icon, image) = task.await;
            let _ = this.update(cx, |this, cx| {
                if this
                    .preview
                    .as_ref()
                    .is_some_and(|(requested, _)| *requested == icon)
                {
                    if image.is_none() && this.current().icon.as_ref() == Some(&icon) {
                        this.error = Some("无法读取此图标，请重新选择或重置。");
                        this.current_mut().icon = None;
                    }
                    if image.is_some() {
                        this.error = None;
                    }
                    this.preview = Some((icon, image));
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn select_glyph(&mut self, name: Option<&str>, cx: &mut Context<Self>) {
        self.preview = None;
        self.show_glyphs = false;
        self.error = None;
        let item = self.current_mut();
        item.icon = None;
        item.glyph = name.map(str::to_owned);
        cx.notify();
    }

    fn glyph_grid(&self, cx: &mut Context<Self>) -> gpui::Div {
        let selected = self.current().glyph.as_deref();
        div()
            .flex()
            .flex_col()
            .children(GLYPHS.chunks(8).map(|row| {
                div().flex().children(row.iter().map(|&(name, icon)| {
                    let picked = selected == Some(name);
                    div()
                        .id(name)
                        .flex_1()
                        .h(theme::h_ctl())
                        .flex()
                        .items_center()
                        .justify_center()
                        .cursor_pointer()
                        .rounded(theme::r_8())
                        .tooltip(crate::workspace::tooltip(glyph_label(name)))
                        .when(picked, |d| d.bg(theme::signal_wash()))
                        .when(!picked, |d| d.hover(|s| s.bg(theme::wash())))
                        .child(
                            gpui::svg()
                                .path(icon.path())
                                .size(theme::scaled_px(17.))
                                .text_color(if picked {
                                    theme::signal()
                                } else {
                                    theme::text()
                                }),
                        )
                        .on_click(
                            cx.listener(move |this, _, _, cx| this.select_glyph(Some(name), cx)),
                        )
                }))
            }))
    }

    fn close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let _ = self.owner.update(cx, |workspace, cx| {
            workspace.command_editor = None;
            cx.notify();
        });
        if let Some(focus) = &self.previous {
            window.focus(focus, cx);
        }
    }

    fn save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.sync(cx);
        if !self.deleted
            && self.preview.as_ref().is_some_and(|(icon, image)| {
                image.is_none() && self.current().icon.as_ref() == Some(icon)
            })
        {
            self.error = Some("正在读取图标。");
            cx.notify();
            return;
        }
        let store = SettingsStore::global(cx);
        let settings = &store.read(cx).settings;
        if let Some((index, original)) = &self.original
            && settings.command_bar.get(*index) != Some(original)
        {
            self.error = Some("此按钮已在其他窗口修改，请重新打开。");
            cx.notify();
            return;
        }
        if !self.deleted {
            for (child, entry) in std::iter::once((None, &self.draft)).chain(
                self.draft
                    .children
                    .iter()
                    .enumerate()
                    .map(|(i, entry)| (Some(i), entry)),
            ) {
                if entry.group() || entry.kind == CommandKind::Legacy {
                    continue;
                }
                if self.original.as_ref().is_some_and(|(_, original)| {
                    std::iter::once(original)
                        .chain(&original.children)
                        .any(|old| old.path == entry.path && old.kind == entry.kind)
                }) {
                    continue;
                }
                let valid = if entry.folder() {
                    entry.path.is_dir()
                } else {
                    entry.path.is_file()
                };
                if !valid {
                    self.select(child, window, cx);
                    self.error = Some("请选择与按钮类型相符的有效路径。");
                    return;
                }
            }
        }
        let index = self.original.as_ref().map(|(index, _)| *index);
        let draft = self.draft.clone();
        store.update(cx, |store, cx| {
            store.update(
                |s| match index {
                    Some(i) if self.deleted => {
                        s.command_bar.remove(i);
                    }
                    Some(i) => s.command_bar[i] = draft,
                    None => s.command_bar.push(draft),
                },
                cx,
            )
        });
        self.close(window, cx);
    }

    fn delete(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(child) = self.child {
            self.draft.children.remove(child);
            self.select(None, window, cx);
        } else if self.original.is_some() {
            self.deleted = true;
            self.save(window, cx);
            self.deleted = false;
        }
    }

    fn add_child(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.sync(cx);
        let children = &mut self.draft.children;
        let child = children.len();
        children.push(fresh());
        self.select(Some(child), window, cx);
    }

    fn choose(&mut self, child: Option<usize>, window: &mut Window, cx: &mut Context<Self>) {
        self.sync(cx);
        self.select(child, window, cx);
    }

    fn list(&self, cx: &mut Context<Self>) -> gpui::Div {
        let mut rows = div().flex().flex_col().gap(theme::s_2());
        let item = &self.draft;
        if item.group() || !item.children.is_empty() {
            let label = if item.path.as_os_str().is_empty() && item.name.is_empty() && !item.group()
            {
                "新按钮".to_string()
            } else {
                item.label()
            };
            rows = rows.child(
                Button::new("command-parent", label)
                    .variant(if self.child.is_none() {
                        ButtonVariant::Primary
                    } else {
                        ButtonVariant::Standard
                    })
                    .on_click(
                        cx.listener(move |this, _, window, cx| this.choose(None, window, cx)),
                    ),
            );
            for (child, entry) in item.children.iter().enumerate() {
                let label = if entry.path.as_os_str().is_empty() && entry.name.is_empty() {
                    "新子项".into()
                } else {
                    entry.label()
                };
                let mut row = div()
                    .flex()
                    .items_center()
                    .gap(theme::s_4())
                    .pl(theme::s_12())
                    .child(
                        Button::new(("command-child", child), label)
                            .variant(if self.child == Some(child) {
                                ButtonVariant::Primary
                            } else {
                                ButtonVariant::Standard
                            })
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.choose(Some(child), window, cx)
                            })),
                    );
                if !SettingsStore::global(cx)
                    .read(cx)
                    .settings
                    .command_bar_locked
                {
                    for (up, arrow) in [(true, "↑"), (false, "↓")] {
                        let enabled = if up {
                            child > 0
                        } else {
                            child + 1 < item.children.len()
                        };
                        row = row.child(
                            Button::new((if up { "child-up" } else { "child-down" }, child), arrow)
                                .disabled(!enabled)
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.sync(cx);
                                    let next = if up { child - 1 } else { child + 1 };
                                    this.draft.children.swap(child, next);
                                    if let Some(current) = this.child {
                                        this.child = Some(if current == child {
                                            next
                                        } else if current == next {
                                            child
                                        } else {
                                            current
                                        });
                                    }
                                    cx.notify();
                                })),
                        );
                    }
                }
                rows = rows.child(row);
            }
            if item.group() {
                rows = rows.child(
                    Button::new("add-command-child", "添加子项")
                        .on_click(cx.listener(|this, _, window, cx| this.add_child(window, cx))),
                );
            }
        }
        rows
    }
}

impl Render for Editor {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.sync(cx);
        let current = self.current();
        let kind = if current.kind == CommandKind::Legacy {
            if current.folder() {
                CommandKind::Folder
            } else {
                CommandKind::File
            }
        } else {
            current.kind
        };
        let mut types = div().flex().gap(theme::s_4());
        for (id, label, option) in [
            ("file", "文件", CommandKind::File),
            ("folder", "文件夹", CommandKind::Folder),
            ("group", "空文件夹", CommandKind::Group),
        ] {
            if option == CommandKind::Group && self.child.is_some() {
                continue;
            }
            types =
                types.child(
                    Button::new(id, label)
                        .variant(if kind == option {
                            ButtonVariant::Primary
                        } else {
                            ButtonVariant::Standard
                        })
                        .disabled(!current.children.is_empty() && kind != option)
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.change_kind(option, window, cx)
                        })),
                );
        }
        let path = field(&self.path, window, cx)
            .flex_1()
            .min_w_0()
            .id("command-path")
            .on_drag_move(|e: &gpui::DragMoveEvent<ExternalPaths>, _, cx| {
                super::external_drop_effect(e, cx, true)
            })
            .drag_over::<ExternalPaths>(|s, _, _, _| s.bg(theme::signal_wash()))
            .drag_over::<DraggedFiles>(|s, _, _, _| s.bg(theme::signal_wash()))
            .on_drop(cx.listener(|this, drag: &ExternalPaths, _, cx| {
                if let Some(path) = drag.paths().first() {
                    this.set_path(path.clone(), cx);
                }
                cx.stop_propagation();
            }))
            .on_drop(cx.listener(|this, drag: &DraggedFiles, _, cx| {
                if let Some((path, _)) = drag.items(cx).into_iter().next() {
                    this.set_path(path, cx);
                }
                cx.stop_propagation();
            }));
        let preview = self
            .preview
            .as_ref()
            .filter(|(icon, _)| current.icon.as_ref() == Some(icon))
            .and_then(|(_, image)| image.clone());
        let preview = if !current.folder() && current.icon.is_none() && current.glyph.is_none() {
            self.owner
                .update(cx, |workspace, cx| {
                    workspace.command_file_icon(&current.path, cx)
                })
                .ok()
                .flatten()
        } else {
            preview
        };
        let icon = current
            .glyph
            .as_deref()
            .map(glyph_label)
            .or_else(|| {
                current
                    .icon
                    .as_ref()
                    .map(|icon| format!("{}, {}", icon.path.display(), icon.index))
            })
            .unwrap_or_else(|| "默认图标".into());
        let mut actions = div().flex().flex_wrap().gap(theme::s_4()).child(
            Button::new("icon-file", "选择图标文件")
                .on_click(cx.listener(|this, _, _, cx| this.pick(true, cx))),
        );
        #[cfg(windows)]
        {
            actions = actions.child(
                Button::new("icon-resource", "选择系统图标库")
                    .on_click(cx.listener(|this, _, window, cx| this.pick_resource(window, cx))),
            );
        }
        let form = div()
            .flex()
            .flex_col()
            .gap(theme::s_8())
            .child("按钮类型")
            .child(types)
            .when(!current.group(), |d| {
                d.child("路径").child(
                    div()
                        .flex()
                        .items_center()
                        .gap(theme::s_4())
                        .child(path)
                        .child(
                            Button::new("choose-path", "浏览")
                                .on_click(cx.listener(|this, _, _, cx| this.pick(false, cx))),
                        ),
                )
            })
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child("文本标签")
                    .when(kind == CommandKind::File, |row| {
                        let editor = cx.weak_entity();
                        row.child(
                            Checkbox::new(
                                "command-show-extension",
                                "显示后缀名",
                                current.show_extension,
                            )
                            .key_stop()
                            .on_toggle(move |checked, _, cx| {
                                let _ = editor.update(cx, |this, cx| {
                                    this.current_mut().show_extension = checked;
                                    cx.notify();
                                });
                            }),
                        )
                    }),
            )
            .child(field(&self.name, window, cx))
            .child("图标")
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(theme::s_8())
                    .child(super::command_icon(
                        &current.path,
                        current.folder(),
                        None,
                        current.builtin_icon(),
                        preview,
                    ))
                    .child(div().min_w_0().truncate().child(icon)),
            )
            .child(
                actions
                    .child(
                        Button::new("icon-builtin", "选择内置图标")
                            .variant(if self.show_glyphs {
                                ButtonVariant::Primary
                            } else {
                                ButtonVariant::Standard
                            })
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.show_glyphs = !this.show_glyphs;
                                cx.notify();
                            })),
                    )
                    .child(
                        Button::new("icon-reset", "重置")
                            .disabled(current.icon.is_none() && current.glyph.is_none())
                            .on_click(cx.listener(|this, _, _, cx| this.select_glyph(None, cx))),
                    ),
            )
            .when(self.show_glyphs, |d| d.child(self.glyph_grid(cx)))
            .children(self.error.map(crate::components::error_line));
        let list = (self.draft.group() || !self.draft.children.is_empty()).then(|| self.list(cx));
        Dialog::new(
            "command-editor",
            if self.child.is_some() {
                "子项属性"
            } else if self.original.is_some() {
                "按钮属性"
            } else {
                "创建按钮"
            },
        )
        .width(DialogWidth::Form)
        .focus_scope(&self.focus)
        .on_dismiss(cx.listener(|this, _, window, cx| this.close(window, cx)))
        .on_key_down(cx.listener(|this, event: &gpui::KeyDownEvent, window, cx| {
            if event.keystroke.key == "escape" {
                this.close(window, cx);
                cx.stop_propagation();
            }
        }))
        .child(
            div()
                .id("command-form")
                .max_h(
                    (window.viewport_size().height - theme::scaled_px(160.))
                        .max(theme::scaled_px(120.)),
                )
                .overflow_y_scroll()
                .flex()
                .flex_col()
                .gap(theme::s_8())
                .when_some(list, |d, list| {
                    d.child(
                        crate::scrollbar::nested(
                            div()
                                .id("command-list")
                                .max_h(theme::scaled_px(150.))
                                .overflow_y_scroll()
                                .track_scroll(&self.list_scroll)
                                .pr(theme::s_12())
                                .child(list),
                            &self.list_scroll,
                            self.list_scrollbar.clone(),
                        )
                        .flex_none(),
                    )
                })
                .child(form.flex_none()),
        )
        .buttons(
            div()
                .flex()
                .gap(theme::s_8())
                .when(self.original.is_some() || self.child.is_some(), |d| {
                    d.child(
                        Button::new("command-delete", "删除")
                            .on_click(cx.listener(|this, _, window, cx| this.delete(window, cx))),
                    )
                })
                .child(div().flex_1())
                .child(
                    Button::new("command-cancel", "取消")
                        .on_click(cx.listener(|this, _, window, cx| this.close(window, cx))),
                )
                .child(
                    Button::new("command-save", "保存")
                        .variant(ButtonVariant::Primary)
                        .on_click(cx.listener(|this, _, window, cx| this.save(window, cx))),
                ),
        )
    }
}
