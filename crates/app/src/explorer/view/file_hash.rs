use std::io::Read;
use std::path::PathBuf;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

use gpui::{
    Bounds, ClickEvent, ClipboardItem, Context, Task, TitlebarOptions, Window, WindowBounds,
    WindowOptions, div, prelude::*, px, size,
};
use rust_i18n::t;
use sha2::Digest;

use crate::{explorer::Explorer, theme};

const ALGORITHMS: &[&str] = &["MD5", "SHA-1", "SHA-256", "SHA-384", "SHA-512"];

impl Explorer {
    pub(in crate::explorer) fn open_file_hashes(
        &self,
        targets: Vec<(PathBuf, bool)>,
        cx: &mut Context<Self>,
    ) {
        let paths: Vec<_> = targets
            .into_iter()
            .filter_map(|(path, dir)| (!dir).then_some(path))
            .collect();
        if paths.is_empty() {
            return;
        }
        let fs = Arc::clone(&self.services.fs);
        cx.defer(move |cx| {
            let bounds = Bounds::centered(None, size(px(740.), px(350.)), cx);
            let options = WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                titlebar: Some(TitlebarOptions {
                    title: Some(t!("sel.file_hash").into_owned().into()),
                    ..Default::default()
                }),
                window_min_size: Some(size(px(460.), px(220.))),
                app_id: crate::app_windows::window_app_id(),
                ..Default::default()
            };
            if let Err(err) = cx.open_window(options, move |_, cx| {
                cx.new(|cx| {
                    let mut view = HashWindow {
                        fs,
                        paths,
                        algorithm: 0,
                        results: Vec::new(),
                        copied: None,
                        cancel: Arc::new(AtomicBool::new(false)),
                        task: None,
                    };
                    view.calculate(0, cx);
                    view
                })
            }) {
                log::error!("Cannot open hash window: {err}");
            }
        });
    }
}

struct HashWindow {
    fs: Arc<dyn arke_core::Fs>,
    paths: Vec<PathBuf>,
    algorithm: usize,
    results: Vec<std::io::Result<String>>,
    copied: Option<usize>,
    cancel: Arc<AtomicBool>,
    task: Option<Task<()>>,
}

impl Drop for HashWindow {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

impl HashWindow {
    fn calculate(&mut self, algorithm: usize, cx: &mut Context<Self>) {
        self.cancel.store(true, Ordering::Relaxed);
        self.cancel = Arc::new(AtomicBool::new(false));
        self.algorithm = algorithm;
        self.results.clear();
        self.copied = None;
        let cancel = Arc::clone(&self.cancel);
        let paths = self.paths.clone();
        let fs = Arc::clone(&self.fs);
        self.task = Some(cx.spawn(async move |this, cx| {
            for path in paths {
                let fs = Arc::clone(&fs);
                let token = Arc::clone(&cancel);
                let result = cx
                    .background_executor()
                    .spawn(async move {
                        let reader = fs.open_sequential(&path)?;
                        digest(reader, algorithm, &token)
                    })
                    .await;
                if cancel.load(Ordering::Relaxed)
                    || this
                        .update(cx, |view, cx| {
                            view.results.push(result);
                            cx.notify();
                        })
                        .is_err()
                {
                    break;
                }
            }
        }));
        cx.notify();
    }
}

fn digest(mut reader: impl Read, algorithm: usize, cancel: &AtomicBool) -> std::io::Result<String> {
    let mut buffer = vec![0; 1024 * 1024];
    let mut feed = |update: &mut dyn FnMut(&[u8])| -> std::io::Result<()> {
        while !cancel.load(Ordering::Relaxed) {
            let n = reader.read(&mut buffer)?;
            if n == 0 {
                return Ok(());
            }
            update(&buffer[..n]);
        }
        Err(std::io::ErrorKind::Interrupted.into())
    };
    if algorithm == 0 {
        let mut hash = md5::Context::new();
        feed(&mut |bytes| hash.consume(bytes))?;
        return Ok(format!("{:x}", hash.finalize()));
    }
    let mut hash: Box<dyn sha2::digest::DynDigest> = match algorithm {
        1 => Box::new(sha1::Sha1::new()),
        2 => Box::new(sha2::Sha256::new()),
        3 => Box::new(sha2::Sha384::new()),
        4 => Box::new(sha2::Sha512::new()),
        _ => unreachable!(),
    };
    feed(&mut |bytes| hash.update(bytes))?;
    Ok(arke_core::format::hex(&hash.finalize()))
}

impl Render for HashWindow {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let mut choices = div().flex().gap(theme::s_4());
        for (index, name) in ALGORITHMS.iter().enumerate() {
            choices = choices.child(
                div()
                    .id(("algorithm", index))
                    .px(theme::s_8())
                    .py(theme::s_6())
                    .rounded(theme::r_8())
                    .cursor_pointer()
                    .hover(|d| d.bg(theme::signal_wash()))
                    .when(index == self.algorithm, |d| {
                        d.bg(theme::signal_wash()).text_color(theme::signal())
                    })
                    .child(*name)
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        if this.algorithm != index {
                            this.calculate(index, cx);
                        }
                    })),
            );
        }
        let mut list = div()
            .id("hash-results")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll();
        for (index, path) in self.paths.iter().enumerate() {
            let row = div().py(theme::s_8()).child(
                div()
                    .truncate()
                    .text_color(theme::text_subtle())
                    .child(arke_core::path::shown_text(path)),
            );
            let row = match self.results.get(index) {
                None => row.child(t!("sel.hash_busy").into_owned()),
                Some(Err(error)) => row.child(error.to_string()),
                Some(Ok(value)) => {
                    let value = value.clone();
                    let mut text = div()
                        .id(("hash", index))
                        .cursor_pointer()
                        .rounded(theme::r_8())
                        .py(theme::s_6())
                        .hover(|d| d.bg(theme::signal_wash()))
                        .text_color(theme::signal())
                        .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                            if let Some(Ok(value)) = this.results.get(index) {
                                cx.write_to_clipboard(ClipboardItem::new_string(value.clone()));
                                this.copied = Some(index);
                                cx.notify();
                            }
                        }));
                    for chunk in value.as_bytes().chunks(32) {
                        text = text.child(div().child(String::from_utf8_lossy(chunk).into_owned()));
                    }
                    row.child(text).when(self.copied == Some(index), |d| {
                        d.child(t!("sel.hash_copied").into_owned())
                    })
                }
            };
            list = list.child(row);
        }
        div()
            .size_full()
            .flex()
            .flex_col()
            .p(theme::s_16())
            .gap(theme::s_8())
            .bg(theme::surface())
            .text_color(theme::text())
            .text_size(theme::fs_12())
            .child(choices)
            .child(list)
    }
}
