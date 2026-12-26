//! A transient, non-activating file preview, independent of the selection and Quick Look.

use super::{AppEvent, PreviewBody, PreviewPane};
use crate::theme::UiFont;
use crate::{explorer::Services, settings::SettingsStore, theme};
use arke_core::{
    Entry,
    filetype::{FileKind, known_kind},
};
use gpui::{
    App, Bounds, Context, Entity, Render, Window, WindowBounds, WindowKind, WindowOptions, div,
    point, prelude::*, px, size,
};
use std::cell::Cell;
use std::path::PathBuf;
use std::rc::Rc;

#[cfg(windows)]
mod desktop;
#[cfg(windows)]
pub(crate) use desktop::start_desktop;

pub(in crate::explorer) fn eligible(path: &std::path::Path, entry: &Entry, cx: &App) -> bool {
    let Some(store) = SettingsStore::try_global(cx) else {
        return false;
    };
    let s = &store.read(cx).settings;
    if !s.auto_preview
        || entry.is_dir_like()
        || entry.is_cloud_placeholder()
        || arke_core::site::off_disk(path)
        || arke_core::archive_path::in_archive(path)
    {
        return false;
    }
    matches!(
        known_kind(path, entry),
        FileKind::Image
            | FileKind::Audio
            | FileKind::Video
            | FileKind::Text
            | FileKind::Code
            | FileKind::Pdf
    ) || arke_core::office::office_kind(&entry.name).is_some()
        || s.hover_extensions
            .split(|c: char| c.is_whitespace() || ",;，；".contains(c))
            .map(|ext| ext.trim_start_matches('*').trim_start_matches('.'))
            .any(|ext| !ext.is_empty() && ext.eq_ignore_ascii_case(entry.extension()))
}

pub(in crate::explorer) struct Hover {
    // Dropping the last sender closes the window even when the pane itself disappears.
    _close: flume::Sender<()>,
    live: Rc<Cell<bool>>,
}

impl Hover {
    pub(in crate::explorer) fn live(&self) -> bool {
        self.live.get()
    }
}

pub(in crate::explorer) fn open(
    services: Services,
    path: PathBuf,
    entry: Entry,
    anchor: (i32, i32),
    owner: Option<gpui::WeakEntity<super::Explorer>>,
    cx: &mut App,
) -> Option<Hover> {
    let s = &SettingsStore::global(cx).read(cx).settings;
    let opacity = f32::from(s.hover_opacity.clamp(20, 100)) / 100.;
    let width = f32::from(s.hover_width.clamp(240, 1600));
    let height = f32::from(s.hover_height.clamp(180, 1200));
    let (close, closed) = flume::bounded::<()>(1);
    let live = Rc::new(Cell::new(true));
    let showing = live.clone();
    let options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds::new(
            point(px(anchor.0 as f32), px(anchor.1 as f32)),
            size(px(width), px(height)),
        ))),
        titlebar: None,
        focus: false,
        show: !cfg!(windows),
        kind: WindowKind::PopUp,
        is_movable: false,
        is_resizable: false,
        is_minimizable: false,
        window_background: gpui::WindowBackgroundAppearance::Transparent,
        ..Default::default()
    };
    let handle = cx
        .open_window(options, move |window, cx| {
            let (tx, rx) = flume::unbounded();
            let pane = cx.new(|cx| {
                let mut pane = PreviewPane::new(services, tx, cx);
                pane.hover = true;
                pane.props.look_open = true;
                pane.props.screen = (window.viewport_size(), window.scale_factor());
                pane.props.width = px(width);
                // The GIF element decodes all its frames. Avoid a second still-image decode.
                if entry.extension().eq_ignore_ascii_case("gif") && entry.size <= 16 * 1024 * 1024 {
                    pane.set_preview(
                        Some(super::Preview {
                            path,
                            entry,
                            body: PreviewBody::Loading(std::time::Instant::now()),
                        }),
                        cx,
                    );
                } else {
                    pane.show(path, entry, cx);
                }
                pane
            });
            cx.new(|cx: &mut Context<PreviewWindow>| {
                cx.observe(&pane, |_, _, cx| cx.notify()).detach();
                let settings = SettingsStore::global(cx);
                cx.observe(&settings, |_, _, cx| cx.notify()).detach();
                let limit = size(px(width), px(height));
                #[cfg(windows)]
                window.defer(cx, move |window, cx| {
                    desktop::stage(window, limit);
                    window.bounds_changed(cx);
                });
                cx.spawn_in(window, async move |this, cx| {
                    while let Ok(event) = rx.recv_async().await {
                        if this
                            .update_in(cx, |this, window, cx| {
                                this.pane.update(cx, |pane, cx| match event {
                                    AppEvent::Preview { generation, data } => {
                                        pane.handle_preview(generation, data, cx)
                                    }
                                    AppEvent::PreviewText { generation, update } => {
                                        pane.handle_preview_text(generation, update, cx)
                                    }
                                    AppEvent::PreviewImages { generation, images } => {
                                        pane.handle_preview_images(generation, images, cx)
                                    }
                                    AppEvent::PanePdfPage(page) => {
                                        pane.handle_pane_pdf_page(page, cx)
                                    }
                                    _ => {}
                                });
                                if this
                                    .pane
                                    .read(cx)
                                    .preview
                                    .as_ref()
                                    .is_some_and(|p| matches!(p.body, PreviewBody::Nothing))
                                    && !this.media
                                {
                                    this.live.set(false);
                                    if let Some(owner) = &this.owner {
                                        let _ = owner.update(cx, |_, cx| cx.notify());
                                    }
                                    window.remove_window();
                                }
                                cx.notify();
                            })
                            .is_err()
                        {
                            break;
                        }
                    }
                })
                .detach();
                let media = pane.read(cx).preview.as_ref().is_some_and(|p| {
                    matches!(
                        known_kind(&p.path, &p.entry),
                        FileKind::Video | FileKind::Audio
                    )
                });
                PreviewWindow {
                    pane,
                    owner,
                    opacity,
                    live: showing,
                    media,
                    anchor,
                    limit,
                    fitted: None,
                    settled: false,
                    placed: false,
                }
            })
        })
        .ok()?;
    cx.spawn(async move |cx| {
        let _ = closed.recv_async().await;
        let _ = handle.update(cx, |view, window, cx| {
            view.pane.update(cx, |pane, cx| {
                pane.forget(cx);
                pane.sync_video(window, cx);
            });
            window.remove_window();
        });
    })
    .detach();
    Some(Hover {
        _close: close,
        live,
    })
}

struct PreviewWindow {
    pane: Entity<PreviewPane>,
    owner: Option<gpui::WeakEntity<super::Explorer>>,
    opacity: f32,
    live: Rc<Cell<bool>>,
    media: bool,
    anchor: (i32, i32),
    limit: gpui::Size<gpui::Pixels>,
    fitted: Option<gpui::Size<gpui::Pixels>>,
    settled: bool,
    placed: bool,
}

// The native window can resize between rendering the view and painting it.
// Fit against the stage's final bounds, after the footer has taken its space.
fn still_picture(
    image: std::sync::Arc<gpui::RenderImage>,
    width: u32,
    height: u32,
) -> gpui::AnyElement {
    gpui::canvas(
        |_, _, _| (),
        move |bounds, (), window, _| {
            if width == 0 || height == 0 {
                return;
            }
            let fit = super::zoom::fit_rect(bounds, width, height);
            if let Err(err) = window.paint_image(bounds, fit, Default::default(), image, 0, false) {
                log::debug!("Hover preview image not drawn: {err}");
            }
        },
    )
    .absolute()
    .inset_0()
    .size_full()
    .into_any_element()
}

impl Render for PreviewWindow {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let owner = self.owner.as_ref().and_then(|owner| owner.upgrade());
        let footer = owner
            .as_ref()
            .and_then(|owner| owner.read(cx).hover_footer());
        let mut progress = None;
        let mut audio = false;
        let mut ready = false;
        let (body, fallback) = self
            .pane
            .update(cx, |pane, cx| {
                pane.sync_video(window, cx);
                let preview = pane.preview.as_ref()?;
                let fallback = format!(
                    "{}\n{} · {} · {}",
                    preview.entry.name,
                    arke_core::format::type_label(&preview.entry),
                    arke_core::format::format_size(preview.entry.size),
                    pane.date_text(preview.entry.modified, crate::prefs::full_dates())
                );
                let body = if preview.entry.extension().eq_ignore_ascii_case("gif")
                    && preview.entry.size <= 16 * 1024 * 1024
                {
                    let resource = gpui::Resource::from(preview.path.clone());
                    window
                        .use_asset::<gpui::ImgResourceLoader>(&resource, cx)?
                        .ok()?;
                    ready = true;
                    gpui::img(gpui::ImageSource::Resource(resource))
                        .autoplay()
                        .id("hover-gif")
                        .absolute()
                        .inset_0()
                        .size_full()
                        .aspect_ratio(1.)
                        .object_fit(gpui::ObjectFit::Contain)
                        .into_any_element()
                } else if let Some(row) = pane.hover_progress(preview) {
                    ready = true;
                    progress = Some(row);
                    audio = pane.audio_shown(preview);
                    if audio {
                        return Some((div().into_any_element(), fallback));
                    }
                    pane.video_player(preview, cx)?
                } else if let PreviewBody::Image {
                    image,
                    width,
                    height,
                    ..
                } = &preview.body
                {
                    ready = true;
                    still_picture(image.clone(), *width, *height)
                } else if let PreviewBody::Pdf(pdf) = &preview.body
                    && pdf.render.pages <= 1
                {
                    let page = &pdf.render;
                    ready = true;
                    still_picture(page.image.clone(), page.width, page.height)
                } else {
                    ready = !matches!(preview.body, PreviewBody::Loading(_))
                        && (!self.media || pane.hover_video_failed());
                    let select = &pane.previewer.look_select;
                    select.begin_frame();
                    PreviewPane::preview_body(
                        preview,
                        &pane.previewer.look_scroll,
                        (
                            pane.previewer.look_scrollbar.clone(),
                            pane.previewer.look_hscrollbar.clone(),
                        ),
                        f32::from(window.viewport_size().width)
                            / f32::from(window.viewport_size().height).max(1.),
                        select,
                    )
                };
                Some((body, fallback))
            })
            .unzip();
        // Keep the popup in the normal frame loop while its caption wraps.
        // Only reveal the content after layout at the final width.
        let limit = self.limit;
        let anchor = self.anchor;
        let view = cx.weak_entity();
        let fitted = self.fitted;
        let settled = self.settled;
        let visible = ready && (!audio || settled);
        #[cfg(windows)]
        if visible && !self.placed {
            let target = fitted.unwrap_or(limit);
            let preview = view.clone();
            window.on_next_frame(move |window, cx| {
                let Some(preview) = preview.upgrade() else {
                    return;
                };
                let current = preview.read(cx);
                if current.placed || current.fitted != fitted || !current.live.get() {
                    return;
                }
                desktop::place(window, anchor, target);
                window.bounds_changed(cx);
                preview.update(cx, |view, _| view.placed = true);
            });
        }
        let placed = self.placed;
        let measure = gpui::canvas(
            move |bounds, window, cx| {
                let footer = bounds.size.height;
                if !audio {
                    return;
                }
                let target = size(limit.width, footer + theme::r_12());
                let changed = fitted != Some(target);
                if !changed && settled {
                    return;
                }
                window.defer(cx, move |window, cx| {
                    if changed {
                        #[cfg(windows)]
                        {
                            if placed {
                                desktop::place(window, anchor, target);
                            } else {
                                desktop::stage(window, target);
                            }
                            window.bounds_changed(cx);
                        }
                        #[cfg(not(windows))]
                        window.resize(target);
                    }
                    let _ = view.update(cx, |view, cx| {
                        view.fitted = Some(target);
                        view.settled = !changed;
                        cx.notify();
                    });
                });
            },
            |_, _, _, _| {},
        );
        div()
            .size_full()
            .flex()
            .flex_col()
            .overflow_hidden()
            .rounded(theme::r_12())
            .bg(theme::frame_solid())
            // Descendant masks are rectangular in GPUI. Keep content inside
            // the rounded background so its antialiased corners remain clear.
            .px(theme::r_12())
            .pt(theme::r_12())
            .opacity(if visible { self.opacity } else { 0. })
            .text_color(theme::text())
            .when(!audio, |root| {
                root.child(
                    div()
                        .relative()
                        .flex_1()
                        .w_full()
                        .min_w_0()
                        .min_h_0()
                        .overflow_hidden()
                        .children(body),
                )
            })
            .child(
                div()
                    .flex_none()
                    .relative()
                    .max_h(if audio {
                        limit.height
                    } else {
                        limit.height * 0.4
                    })
                    .min_w_0()
                    .w_full()
                    .child(measure.absolute().inset_0().size_full())
                    .overflow_hidden()
                    .py(theme::s_6())
                    .ui_font()
                    .text_size(theme::fs_12())
                    .whitespace_normal()
                    .children(progress)
                    .child(footer.unwrap_or_else(|| {
                        div().child(fallback.unwrap_or_default()).into_any_element()
                    })),
            )
    }
}
