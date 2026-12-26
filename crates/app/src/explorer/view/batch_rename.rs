use crate::chrome::ChromeExt as _;
use crate::components::{Button, ButtonVariant, Checkbox, field};
use crate::explorer::{Explorer, ops::OpFollowUp};
use crate::shell::FileOp;
use crate::splitter::{DragEnd, Look, Splitter};
use crate::text_input::{InputEvent, TextInput};
use crate::theme::{self, UiFont as _};
use gpui::{
    Bounds, Context, Div, Entity, Render, Task, TitlebarOptions, UniformListScrollHandle,
    WeakEntity, Window, WindowBounds, WindowOptions, div, prelude::*, px, size, uniform_list,
};
use std::cell::Cell;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

mod rules;
use rules::{Listing, Rules, Target};

impl Explorer {
    pub(in crate::explorer) fn can_batch_rename(&self) -> bool {
        self.model.is_some()
            && !self.search.mode
            && self.current_path().is_some_and(|path| {
                !arke_core::site::off_disk(path)
                    && !arke_core::archive_path::in_archive(path)
                    && !super::cells::lists_shares(Some(path))
            })
    }

    pub(in crate::explorer) fn open_batch_rename(&self, cx: &mut Context<Self>) {
        if !self.can_batch_rename() {
            return;
        }
        let Some(root) = self.current_path().map(ToOwned::to_owned) else {
            return;
        };
        let owner = cx.weak_entity();
        let fs = self.services.fs.clone();
        cx.defer(move |cx| {
            let options = WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(Bounds::centered(
                    None,
                    size(px(960.), px(610.)),
                    cx,
                ))),
                window_min_size: Some(size(px(700.), px(400.))),
                titlebar: Some(TitlebarOptions {
                    title: Some("批量重命名".into()),
                    appears_transparent: true,
                    ..Default::default()
                }),
                window_decorations: Some(crate::chrome::DECORATIONS),
                window_background: if theme::mica() {
                    gpui::WindowBackgroundAppearance::MicaBackdrop
                } else {
                    gpui::WindowBackgroundAppearance::Opaque
                },
                app_id: crate::app_windows::window_app_id(),
                ..Default::default()
            };
            if let Err(err) = cx.open_window(options, move |_, cx| {
                cx.new(|cx| RenameWindow::new(owner, fs, root, cx))
            }) {
                log::error!("Cannot open batch rename: {err}");
            }
        });
    }
}

#[derive(Clone, Copy)]
enum Field {
    Pattern,
    Start,
    Step,
    Digits,
    Extension,
    Find,
    Replace,
    Prefix,
    Suffix,
    Insert,
    InsertAt,
    Remove,
    RemoveAt,
    Count,
}

struct RenameWindow {
    owner: WeakEntity<Explorer>,
    root: PathBuf,
    fs: Arc<dyn arke_core::Fs>,
    target: Target,
    recursive: bool,
    page: usize,
    inputs: Vec<Entity<TextInput>>,
    rules: Rules,
    listing: Option<Listing>,
    selected: Option<usize>,
    descending: bool,
    changed: usize,
    error: Option<String>,
    scroll: UniformListScrollHandle,
    drag: crate::scrollbar::ScrollbarDrag,
    column_share: f32,
    header_width: Rc<Cell<gpui::Pixels>>,
    column_drag: Option<(gpui::Pixels, f32)>,
    task: Option<Task<()>>,
    cancel: Arc<AtomicBool>,
}

impl Drop for RenameWindow {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

impl RenameWindow {
    fn new(
        owner: WeakEntity<Explorer>,
        fs: Arc<dyn arke_core::Fs>,
        root: PathBuf,
        cx: &mut Context<Self>,
    ) -> Self {
        let inputs = [
            "*  原文件名    #  编号",
            "",
            "",
            "",
            "保留原扩展名",
            "",
            "",
            "",
            "",
            "",
            "",
            "",
            "",
            "",
        ]
        .into_iter()
        .enumerate()
        .map(|(i, hint)| {
            let input = cx.new(|cx| TextInput::new(hint, cx).key_stop());
            if matches!(i, 1 | 2 | 3 | 10 | 12 | 13) {
                input.update(cx, |input, cx| {
                    input.set_text(if i == 13 { "0" } else { "1" }, cx)
                });
            }
            cx.subscribe(&input, |this: &mut Self, _, event, cx| {
                if matches!(event, InputEvent::Changed) {
                    this.refresh(cx);
                }
            })
            .detach();
            input
        })
        .collect();
        let mut view = Self {
            owner,
            root,
            fs,
            target: Target::Files,
            recursive: false,
            page: 0,
            inputs,
            rules: Rules {
                pad: true,
                ..Default::default()
            },
            listing: None,
            selected: None,
            descending: false,
            changed: 0,
            error: None,
            scroll: UniformListScrollHandle::new(),
            drag: Default::default(),
            column_share: 0.5,
            header_width: Default::default(),
            column_drag: None,
            task: None,
            cancel: Default::default(),
        };
        view.scan(cx);
        view
    }

    fn scan(&mut self, cx: &mut Context<Self>) {
        self.cancel.store(true, Ordering::Relaxed);
        self.cancel = Default::default();
        let cancel = self.cancel.clone();
        let root = self.root.clone();
        let fs = self.fs.clone();
        let (target, recursive) = (self.target, self.recursive);
        self.listing = None;
        self.selected = None;
        self.descending = false;
        self.error = None;
        self.changed = 0;
        self.scroll = UniformListScrollHandle::new();
        let work = cx
            .background_executor()
            .spawn(async move { rules::scan(&*fs, &root, target, recursive, &cancel) });
        self.task = Some(cx.spawn(async move |this, cx| {
            let result = work.await;
            let _ = this.update(cx, |this, cx| {
                match result {
                    Ok(listing) => {
                        this.listing = Some(listing);
                        this.refresh(cx);
                    }
                    Err(message) => this.error = Some(message),
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn refresh(&mut self, cx: &mut Context<Self>) {
        let text = |field: Field| self.inputs[field as usize].read(cx).text().to_owned();
        let number = |field: Field, min: u64, max: u64| {
            text(field)
                .parse::<u64>()
                .ok()
                .filter(|n| (min..=max).contains(n))
        };
        let r = &mut self.rules;
        r.pattern = text(Field::Pattern);
        r.extension = text(Field::Extension);
        r.find = text(Field::Find);
        r.replace = text(Field::Replace);
        r.prefix = text(Field::Prefix);
        r.suffix = text(Field::Suffix);
        r.insert = text(Field::Insert);
        r.remove = text(Field::Remove);
        let digits = number(Field::Digits, 1, 32);
        let start = number(Field::Start, 1, u32::MAX.into());
        let step = number(Field::Step, 1, u32::MAX.into());
        let insert = number(Field::InsertAt, 1, 65535);
        let remove = number(Field::RemoveAt, 1, 65535);
        let count = number(Field::Count, 0, 65535);
        let valid = [digits, start, step, insert, remove, count]
            .iter()
            .all(Option::is_some);
        r.digits = digits.unwrap_or(1) as usize;
        r.start = start.unwrap_or(1);
        r.step = step.unwrap_or(1);
        r.insert_at = insert.unwrap_or(1) as usize;
        r.remove_at = remove.unwrap_or(1) as usize;
        r.count = count.unwrap_or(0) as usize;
        if let Some(listing) = &mut self.listing {
            self.changed = r.preview(listing);
            self.error = if !valid {
                Some("请检查编号、位数和字符位置。".into())
            } else {
                listing.items.iter().find_map(|item| {
                    item.error
                        .as_ref()
                        .map(|e| format!("{}：{e}", item.preview))
                })
            };
        }
        cx.notify();
    }

    fn apply(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.changed == 0 || self.error.is_some() {
            return;
        }
        let Some(listing) = &self.listing else { return };
        let mut items: Vec<_> = listing
            .items
            .iter()
            .filter(|item| {
                item.checked
                    && item
                        .path
                        .file_name()
                        .is_some_and(|n| n != item.preview.as_str())
            })
            .map(|item| (item.path.clone(), item.preview.clone()))
            .collect();
        // All source paths still refer to the original hierarchy.
        items.sort_by_key(|(path, _)| std::cmp::Reverse(path.components().count()));
        let root = &self.root;
        let result = self.owner.update(cx, |view, cx| {
            if view.current_path() != Some(root.as_path()) {
                return false;
            }
            view.run_op(FileOp::RenameMany { items }, OpFollowUp::default(), cx);
            true
        });
        if matches!(result, Ok(true)) {
            window.remove_window();
        } else {
            self.error = Some("当前文件夹已改变，请重新打开批量重命名。".into());
            cx.notify();
        }
    }

    fn input(&self, id: Field, window: &Window, cx: &Context<Self>) -> Div {
        field(&self.inputs[id as usize], window, cx)
            .min_w_0()
            .flex_1()
    }

    fn line(&self, title: &'static str, id: Field, window: &Window, cx: &Context<Self>) -> Div {
        div()
            .flex()
            .items_center()
            .gap(theme::s_8())
            .child(div().w(theme::scaled_px(92.)).child(title))
            .child(self.input(id, window, cx))
    }

    fn flag(
        &self,
        id: &'static str,
        label: &'static str,
        checked: bool,
        set: fn(&mut Rules, bool),
        cx: &Context<Self>,
    ) -> Checkbox {
        let this = cx.weak_entity();
        Checkbox::new(id, label, checked)
            .key_stop()
            .on_toggle(move |on, _, cx| {
                let _ = this.update(cx, |view, cx| {
                    set(&mut view.rules, on);
                    view.refresh(cx);
                });
            })
    }

    fn options(&self, window: &Window, cx: &Context<Self>) -> Div {
        let mut panel = div().flex().flex_col().gap(theme::s_8());
        let r = &self.rules;
        match self.page {
            0 => {
                panel = panel.child(self.line("命名规则", Field::Pattern, window, cx));
                for (title, id) in [
                    ("开始于", Field::Start),
                    ("增量", Field::Step),
                    ("位数", Field::Digits),
                ] {
                    panel = panel.child(self.line(title, id, window, cx));
                }
                panel = panel
                    .child(self.flag("pad", "不足位补齐", r.pad, |r, on| r.pad = on, cx))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(theme::s_8())
                            .child(self.flag(
                                "letters",
                                "字母编号",
                                r.letters,
                                |r, on| r.letters = on,
                                cx,
                            ))
                            .when(r.letters, |d| {
                                d.child(self.flag(
                                    "upper",
                                    "大写字母",
                                    r.upper,
                                    |r, on| r.upper = on,
                                    cx,
                                ))
                            }),
                    )
                    .child(self.line("扩展名改成", Field::Extension, window, cx))
                    .child("大小写")
                    .child(
                        div().flex().flex_wrap().gap(theme::s_4()).children(
                            [
                                "不改变",
                                "文件名小写",
                                "扩展名小写",
                                "全部小写",
                                "文件名大写",
                                "扩展名大写",
                                "全部大写",
                            ]
                            .into_iter()
                            .enumerate()
                            .map(|(i, label)| {
                                Button::new(("case", i), label)
                                    .variant(variant(r.case == i))
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.rules.case = i;
                                        this.refresh(cx);
                                    }))
                            }),
                        ),
                    )
                    .child(self.flag(
                        "resolve",
                        "自动解决命名冲突",
                        r.resolve,
                        |r, on| r.resolve = on,
                        cx,
                    ));
            }
            1 => {
                panel = panel
                    .child(self.line("查找", Field::Find, window, cx))
                    .child(self.line("替换成", Field::Replace, window, cx))
                    .child(self.flag(
                        "replace-ext",
                        "包含扩展名",
                        r.replace_ext,
                        |r, on| r.replace_ext = on,
                        cx,
                    ));
            }
            _ => {
                for (label, id) in [
                    ("文件名前添加", Field::Prefix),
                    ("文件名后添加", Field::Suffix),
                    ("插入字符串", Field::Insert),
                    ("插入位置", Field::InsertAt),
                ] {
                    panel = panel.child(self.line(label, id, window, cx));
                }
                panel = panel
                    .child(self.flag(
                        "add-ext",
                        "添加时包含扩展名",
                        r.add_ext,
                        |r, on| r.add_ext = on,
                        cx,
                    ))
                    .child(self.line("删除字符串", Field::Remove, window, cx))
                    .child(self.line("删除起始位置", Field::RemoveAt, window, cx))
                    .child(self.line("删除字符数", Field::Count, window, cx))
                    .child(self.flag(
                        "remove-ext",
                        "删除时包含扩展名",
                        r.remove_ext,
                        |r, on| r.remove_ext = on,
                        cx,
                    ));
            }
        }
        panel
    }

    fn sort(&mut self, cx: &mut Context<Self>) {
        let Some(list) = &mut self.listing else {
            return;
        };
        self.descending = !self.descending;
        list.items.sort_by(|a, b| {
            let order = a
                .path
                .file_name()
                .cmp(&b.path.file_name())
                .then_with(|| a.path.cmp(&b.path));
            if self.descending {
                order.reverse()
            } else {
                order
            }
        });
        self.selected = None;
        self.scroll = UniformListScrollHandle::new();
        self.refresh(cx);
    }

    fn move_row(&mut self, direction: usize, cx: &mut Context<Self>) {
        let (Some(list), Some(from)) = (&mut self.listing, self.selected) else {
            return;
        };
        let last = list.items.len().saturating_sub(1);
        let to = match direction {
            0 => 0,
            1 => from.saturating_sub(1),
            2 => (from + 1).min(last),
            _ => last,
        };
        if from != to {
            let item = list.items.remove(from);
            list.items.insert(to, item);
            self.selected = Some(to);
            self.scroll
                .scroll_to_item(to, gpui::ScrollStrategy::Nearest);
            self.refresh(cx);
        }
    }

    fn title_bar(window: &Window) -> Div {
        div()
            .flex()
            .flex_none()
            .items_center()
            .h(theme::h_bar())
            .child(
                div()
                    .id("batch-rename-title")
                    .caption_area(gpui::WindowControlArea::Drag)
                    .h_full()
                    .flex_1()
                    .flex()
                    .items_center()
                    .px(theme::s_16())
                    .text_size(theme::fs_13())
                    .text_color(theme::text_muted())
                    .child("批量重命名"),
            )
            .child(crate::explorer::caption_buttons(window))
            .child(
                div()
                    .id("batch-title-end")
                    .caption_area(gpui::WindowControlArea::Drag)
                    .h_full()
                    .w(theme::s_8()),
            )
    }

    fn column_splitter(&self, cx: &Context<Self>) -> impl IntoElement {
        let hit = div()
            .absolute()
            .top_0()
            .bottom_0()
            .right(-theme::s_4())
            .w(theme::s_8())
            .flex()
            .justify_center();
        let line = div()
            .my_auto()
            .w(px(1.))
            .h(theme::icon())
            .bg(theme::line_strong());
        Splitter::new("rename-column-resize", gpui::CursorStyle::ResizeLeftRight)
            .look(Look::Subtle)
            .dragging(self.column_drag.is_some())
            .on_start(cx.listener(|this, event: &gpui::MouseDownEvent, _, cx| {
                this.column_drag = Some((event.position.x, this.column_share));
                cx.notify();
            }))
            .on_drag(cx.listener(|this, event: &gpui::MouseMoveEvent, _, cx| {
                let Some((start, share)) = this.column_drag else {
                    return;
                };
                let width = this.header_width.get();
                if width <= px(0.) {
                    return;
                }
                let min = (theme::scaled_px(96.) / width).min(0.5);
                this.column_share =
                    (share + (event.position.x - start) / width).clamp(min, 1. - min);
                cx.notify();
            }))
            .on_double_click(cx.listener(|this, _: &gpui::MouseDownEvent, _, cx| {
                this.column_share = 0.5;
                cx.notify();
            }))
            .on_end(cx.listener(|this, _: &DragEnd, _, cx| {
                if this.column_drag.take().is_some() {
                    cx.notify();
                }
            }))
            .render(hit, line)
    }

    fn table(&self, cx: &Context<Self>) -> Div {
        let width = Rc::clone(&self.header_width);
        let count = self.listing.as_ref().map_or(0, |list| list.items.len());
        let list = uniform_list(
            "rename-list",
            count,
            cx.processor(|this, range: std::ops::Range<usize>, _, cx| {
                let Some(listing) = &this.listing else {
                    return Vec::new();
                };
                range
                    .filter_map(|index| {
                        let item = listing.items.get(index)?;
                        let original = item
                            .path
                            .strip_prefix(&this.root)
                            .unwrap_or(&item.path)
                            .to_string_lossy()
                            .into_owned();
                        let preview = item.preview.clone();
                        let weak = cx.weak_entity();
                        let check =
                            Checkbox::new(("rename-check", index), original.clone(), item.checked)
                                .min_w_0()
                                .overflow_hidden()
                                .whitespace_nowrap()
                                .on_toggle(move |on, _, cx| {
                                    let _ = weak.update(cx, |this, cx| {
                                        if let Some(item) = this
                                            .listing
                                            .as_mut()
                                            .and_then(|list| list.items.get_mut(index))
                                        {
                                            item.checked = on;
                                            this.refresh(cx);
                                        }
                                    });
                                });
                        Some(
                            div()
                                .id(("rename-row", index))
                                .w_full()
                                .h(theme::h_row())
                                .flex()
                                .items_center()
                                .px(theme::s_8())
                                .when(index % 2 == 1, |d| d.bg(theme::wash()))
                                .when(this.selected == Some(index), |d| d.bg(theme::signal_wash()))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.selected = Some(index);
                                    cx.notify();
                                }))
                                .child(
                                    div()
                                        .flex_none()
                                        .w(gpui::relative(this.column_share))
                                        .min_w_0()
                                        .overflow_hidden()
                                        .child(check)
                                        .id(("original", index))
                                        .tooltip(crate::workspace::tooltip(original)),
                                )
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .truncate()
                                        .px(theme::s_8())
                                        .id(("preview", index))
                                        .tooltip(crate::workspace::tooltip(preview.clone()))
                                        .when(item.error.is_some(), |d| {
                                            d.text_color(theme::danger())
                                        })
                                        .when(!item.checked, |d| d.text_color(theme::text_subtle()))
                                        .child(preview),
                                ),
                        )
                    })
                    .collect::<Vec<_>>()
            }),
        )
        .track_scroll(&self.scroll)
        .flex_1()
        .pr(theme::s_12());
        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .rounded(theme::r_8())
            .overflow_hidden()
            .bg(theme::surface())
            .child(
                div()
                    .flex()
                    .items_center()
                    .h(theme::h_row())
                    .px(theme::s_8())
                    .pr(theme::s_20())
                    .bg(theme::wash())
                    .relative()
                    .child(
                        gpui::canvas(
                            move |bounds, _, _| width.set(bounds.size.width),
                            |_, (), _, _| {},
                        )
                        .absolute()
                        .left(theme::s_8())
                        .right(theme::s_20())
                        .h_full(),
                    )
                    .child(
                        div()
                            .relative()
                            .id("sort-original")
                            .flex_none()
                            .w(gpui::relative(self.column_share))
                            .min_w_0()
                            .h_full()
                            .flex()
                            .items_center()
                            .cursor_pointer()
                            .child("原文件名")
                            .child(self.column_splitter(cx))
                            .on_click(cx.listener(|this, _, _, cx| this.sort(cx))),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .px(theme::s_8())
                            .child("重命名预览"),
                    ),
            )
            .child(
                div()
                    .relative()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_h_0()
                    .child(list)
                    .child(crate::scrollbar::scrollbar(
                        self.scroll.0.borrow().base_handle.clone(),
                        self.drag.clone(),
                    )),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(theme::s_4())
                    .p(theme::s_6())
                    .children(
                        ["置顶", "上移", "下移", "置底"]
                            .into_iter()
                            .enumerate()
                            .map(|(i, label)| {
                                Button::new(("move-row", i), label)
                                    .disabled(self.selected.is_none_or(|row| {
                                        if i < 2 { row == 0 } else { row + 1 >= count }
                                    }))
                                    .on_click(
                                        cx.listener(move |this, _, _, cx| this.move_row(i, cx)),
                                    )
                            }),
                    ),
            )
    }
}

fn variant(selected: bool) -> ButtonVariant {
    if selected {
        ButtonVariant::Primary
    } else {
        ButtonVariant::Standard
    }
}

impl Render for RenameWindow {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let mut scope = div()
            .flex()
            .items_center()
            .gap(theme::s_8())
            .child("重命名目标");
        for (i, (label, target)) in [
            ("文件", Target::Files),
            ("文件夹", Target::Folders),
            ("两者", Target::Both),
        ]
        .into_iter()
        .enumerate()
        {
            scope = scope.child(
                Button::new(("target", i), label)
                    .variant(variant(self.target == target))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if this.target != target {
                            this.target = target;
                            this.scan(cx);
                        }
                    })),
            );
        }
        let weak = cx.weak_entity();
        scope = scope.child(
            Checkbox::new("recursive", "包含子目录", self.recursive)
                .key_stop()
                .on_toggle(move |on, _, cx| {
                    let _ = weak.update(cx, |this, cx| {
                        this.recursive = on;
                        this.scan(cx);
                    });
                }),
        );
        let tabs = div().flex().gap(theme::s_4()).children(
            ["命名规则", "替换", "添加/删除"]
                .into_iter()
                .enumerate()
                .map(|(i, label)| {
                    Button::new(("page", i), label)
                        .variant(variant(self.page == i))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.page = i;
                            cx.notify();
                        }))
                }),
        );
        let status = self.error.clone().unwrap_or_else(|| {
            self.listing.as_ref().map_or_else(
                || "正在读取文件夹…".to_owned(),
                |list| format!("共 {} 项，{} 项将重命名", list.items.len(), self.changed),
            )
        });
        div()
            .size_full()
            .relative()
            .flex()
            .flex_col()
            .ui_font()
            .text_size(theme::fs_14())
            .text_color(theme::text())
            .bg(theme::frame())
            .on_key_down(cx.listener(|_, event: &gpui::KeyDownEvent, window, cx| {
                if event.keystroke.key == "escape" {
                    window.remove_window();
                    cx.stop_propagation();
                }
            }))
            .child(Self::title_bar(window))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_h_0()
                    .px(theme::s_16())
                    .pb(theme::s_16())
                    .gap(theme::s_12())
                    .child(
                        div()
                            .truncate()
                            .child(self.root.to_string_lossy().into_owned()),
                    )
                    .child(scope)
                    .child(
                        div()
                            .flex()
                            .flex_1()
                            .min_h_0()
                            .gap(theme::s_16())
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .w(theme::scaled_px(320.))
                                    .flex_none()
                                    .gap(theme::s_12())
                                    .child(tabs)
                                    .child(
                                        div()
                                            .id("rename-rules")
                                            .flex_1()
                                            .min_h_0()
                                            .overflow_y_scroll()
                                            .child(self.options(window, cx)),
                                    ),
                            )
                            .child(self.table(cx)),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(theme::s_8())
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .when(self.error.is_some(), |d| d.text_color(theme::danger()))
                                    .child(status),
                            )
                            .child(
                                Button::new("cancel", "取消")
                                    .on_click(|_, window, _| window.remove_window()),
                            )
                            .child(
                                Button::new("rename", "开始重命名")
                                    .variant(ButtonVariant::Primary)
                                    .disabled(self.changed == 0 || self.error.is_some())
                                    .on_click(
                                        cx.listener(|this, _, window, cx| this.apply(window, cx)),
                                    ),
                            ),
                    ),
            )
            .children(crate::chrome::resize_frame(window))
    }
}
