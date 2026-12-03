//! Read-only PDF viewer.
//!
//! PDF files open in a tab that shows every page in a scrolling column. Pages are rendered
//! with [`hayro`] on a dedicated thread, only when they scroll into view, and only a limited
//! number of rendered pages are kept in memory.

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{Arc, mpsc},
};

use anyhow::{Context as _, Result, anyhow};
use file_icons::FileIcons;
use futures::{StreamExt as _, channel::mpsc as async_mpsc};
use gpui::{
    AnyElement, App, Context, Entity, EventEmitter, FocusHandle, Focusable, ImageSource,
    InteractiveElement, IntoElement, ListAlignment, ListState, ParentElement, PinchEvent, Pixels,
    Render, RenderImage, SharedString, Size, Styled, Task, WeakEntity, Window, actions, div, img,
    list, px, size,
};
use hayro::{
    PixmapSettings, RenderCache, RenderSettings,
    hayro_interpret::InterpreterSettings,
    hayro_syntax::{LoadPdfError, Pdf},
    vello_cpu::color::palette::css::WHITE,
};
use project::{Project, ProjectEntryId, ProjectPath};
use settings::Settings as _;
use smallvec::SmallVec;
use ui::prelude::*;
use util::paths::PathExt as _;
use workspace::{
    ItemSettings, Pane,
    invalid_item_view::InvalidItemView,
    item::{Item, ProjectItem},
};

actions!(
    pdf_viewer,
    [
        /// Zoom in the PDF.
        ZoomIn,
        /// Zoom out the PDF.
        ZoomOut,
        /// Fit the pages to the width of the pane.
        ResetZoom
    ]
);

const PDF_EXTENSION: &str = "pdf";
/// Zoom is relative to the width of the pane: 1.0 fits the widest page to the pane.
const MIN_ZOOM: f32 = 0.2;
const MAX_ZOOM: f32 = 1.0;
const ZOOM_STEP: f32 = 1.1;
const PAGE_GAP: f32 = 12.0;
const SIDE_PADDING: f32 = 16.0;
/// Rendered pages kept in memory. Pages further away are rendered again when needed.
const MAX_CACHED_PAGES: usize = 12;
/// Largest side of a rendered page, in pixels (hayro uses 16-bit dimensions).
const MAX_RENDER_DIMENSION: f32 = 8192.0;
/// Re-render a page when the wanted resolution differs this much from the cached one.
const RERENDER_RATIO: f32 = 1.25;

pub fn init(cx: &mut App) {
    workspace::register_project_item::<PdfView>(cx);
}

fn is_pdf_path(path: &Path) -> bool {
    path.extension()
        .is_some_and(|extension| extension.eq_ignore_ascii_case(PDF_EXTENSION))
}

/// The contents of a PDF file in the project.
pub struct PdfItem {
    project_path: ProjectPath,
    entry_id: Option<ProjectEntryId>,
    abs_path: PathBuf,
    bytes: Arc<Vec<u8>>,
}

impl project::ProjectItem for PdfItem {
    fn try_open(
        project: &Entity<Project>,
        path: &ProjectPath,
        cx: &mut App,
    ) -> Option<Task<Result<Entity<Self>>>> {
        // For single-file worktrees the relative path is empty, so check the absolute path.
        let abs_path = project.read(cx).absolute_path(path, cx)?;
        if !is_pdf_path(&abs_path) {
            return None;
        }
        // Reading the bytes of a remote file needs a round-trip through the server; only
        // local projects are supported for now.
        if !project.read(cx).is_local() {
            return None;
        }

        let fs = project.read(cx).fs().clone();
        let entry_id = project
            .read(cx)
            .entry_for_path(path, cx)
            .map(|entry| entry.id);
        let project_path = path.clone();
        Some(cx.spawn(async move |cx| {
            let bytes = fs
                .load_bytes(&abs_path)
                .await
                .with_context(|| format!("reading {}", abs_path.display()))?;
            Ok(cx.new(|_| PdfItem {
                project_path,
                entry_id,
                abs_path,
                bytes: Arc::new(bytes),
            }))
        }))
    }

    fn entry_id(&self, _: &App) -> Option<ProjectEntryId> {
        self.entry_id
    }

    fn project_path(&self, _: &App) -> Option<ProjectPath> {
        Some(self.project_path.clone())
    }

    fn is_dirty(&self) -> bool {
        false
    }
}

struct RenderRequest {
    page_index: usize,
    scale: f32,
}

enum WorkerMessage {
    Loaded(Vec<Size<f32>>),
    Failed(SharedString),
    Rendered {
        page_index: usize,
        scale: f32,
        image: Arc<RenderImage>,
    },
}

enum LoadState {
    Loading,
    Failed(SharedString),
    Loaded,
}

struct RenderedPage {
    image: Arc<RenderImage>,
    scale: f32,
    last_used: u64,
}

pub struct PdfView {
    pdf_item: Entity<PdfItem>,
    focus_handle: FocusHandle,
    list_state: ListState,
    load_state: LoadState,
    /// Page sizes in PDF points, after rotation.
    page_sizes: Vec<Size<f32>>,
    rendered_pages: HashMap<usize, RenderedPage>,
    /// Pages sent to the render thread, with the scale they were requested at.
    pending_pages: HashMap<usize, f32>,
    use_counter: u64,
    zoom: f32,
    /// PDF points to logical pixels, as used by the last layout.
    points_to_pixels: f32,
    /// List width seen by the last render, to notice resizes.
    last_viewport_width: Pixels,
    render_requests: Option<mpsc::Sender<RenderRequest>>,
    _receive_task: Task<Result<()>>,
}

impl PdfView {
    fn new(pdf_item: Entity<PdfItem>, cx: &mut Context<Self>) -> Self {
        let bytes = pdf_item.read(cx).bytes.clone();
        let (request_sender, request_receiver) = mpsc::channel();
        let (result_sender, mut result_receiver) = async_mpsc::unbounded();

        let spawn_result = std::thread::Builder::new()
            .name("pdf-render".to_string())
            .spawn(move || run_render_worker(bytes, request_receiver, result_sender));
        let (load_state, render_requests) = match spawn_result {
            Ok(_) => (LoadState::Loading, Some(request_sender)),
            Err(error) => {
                log::error!("failed to start the PDF render thread: {error}");
                (
                    LoadState::Failed("Could not start the PDF renderer.".into()),
                    None,
                )
            }
        };

        let receive_task = cx.spawn(async move |this: WeakEntity<Self>, cx| {
            while let Some(message) = result_receiver.next().await {
                this.update(cx, |this, cx| this.handle_worker_message(message, cx))?;
            }
            anyhow::Ok(())
        });

        Self {
            pdf_item,
            focus_handle: cx.focus_handle(),
            list_state: ListState::new(0, ListAlignment::Top, px(1000.)),
            load_state,
            page_sizes: Vec::new(),
            rendered_pages: HashMap::default(),
            pending_pages: HashMap::default(),
            use_counter: 0,
            zoom: MAX_ZOOM,
            points_to_pixels: 1.0,
            last_viewport_width: px(0.),
            render_requests,
            _receive_task: receive_task,
        }
    }

    fn handle_worker_message(&mut self, message: WorkerMessage, cx: &mut Context<Self>) {
        match message {
            WorkerMessage::Loaded(page_sizes) => {
                self.list_state.reset(page_sizes.len());
                self.page_sizes = page_sizes;
                self.load_state = LoadState::Loaded;
            }
            WorkerMessage::Failed(message) => {
                self.load_state = LoadState::Failed(message);
            }
            WorkerMessage::Rendered {
                page_index,
                scale,
                image,
            } => {
                if self
                    .pending_pages
                    .get(&page_index)
                    .is_some_and(|pending_scale| *pending_scale == scale)
                {
                    self.pending_pages.remove(&page_index);
                }
                self.use_counter += 1;
                self.rendered_pages.insert(
                    page_index,
                    RenderedPage {
                        image,
                        scale,
                        last_used: self.use_counter,
                    },
                );
                self.evict_pages(cx);
            }
        }
        cx.notify();
    }

    /// Drops the least recently shown pages, keeping at most `MAX_CACHED_PAGES`.
    fn evict_pages(&mut self, cx: &mut Context<Self>) {
        while self.rendered_pages.len() > MAX_CACHED_PAGES {
            let Some(oldest) = self
                .rendered_pages
                .iter()
                .min_by_key(|(_, page)| page.last_used)
                .map(|(page_index, _)| *page_index)
            else {
                break;
            };
            if let Some(page) = self.rendered_pages.remove(&oldest) {
                cx.drop_image(page.image, None);
            }
        }
    }

    /// PDF points to logical pixels: the widest page fits the pane at zoom 1.0.
    fn page_scale(&self, viewport_width: Pixels) -> f32 {
        let viewport_width = f32::from(viewport_width);
        let widest_page = self
            .page_sizes
            .iter()
            .map(|page_size| page_size.width)
            .fold(0.0_f32, f32::max);
        if viewport_width <= 0.0 || widest_page <= 0.0 {
            return 1.0;
        }
        ((viewport_width - 2.0 * SIDE_PADDING).max(1.0) / widest_page) * self.zoom
    }

    fn render_page(
        &mut self,
        page_index: usize,
        window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(page_size) = self.page_sizes.get(page_index).copied() else {
            return div().into_any_element();
        };
        let points_to_pixels = self.points_to_pixels;
        let width = page_size.width * points_to_pixels;
        let height = page_size.height * points_to_pixels;
        let max_scale = MAX_RENDER_DIMENSION / page_size.width.max(page_size.height).max(1.0);
        let wanted_scale = (points_to_pixels * window.scale_factor()).min(max_scale);

        self.use_counter += 1;
        let use_counter = self.use_counter;
        let image = self.rendered_pages.get_mut(&page_index).map(|page| {
            page.last_used = use_counter;
            (page.image.clone(), page.scale)
        });
        let needs_render = match &image {
            Some((_, scale)) => {
                let ratio = wanted_scale / scale;
                !(1.0 / RERENDER_RATIO..=RERENDER_RATIO).contains(&ratio)
            }
            None => true,
        };
        if needs_render {
            self.request_render(page_index, wanted_scale);
        }

        let page = div()
            .w(px(width))
            .h(px(height))
            .bg(gpui::white())
            .shadow_md()
            .when_some(image, |page, (image, _)| {
                page.child(img(ImageSource::Render(image)).w(px(width)).h(px(height)))
            });

        h_flex()
            .w_full()
            .justify_center()
            .pt(px(if page_index == 0 { PAGE_GAP } else { 0.0 }))
            .pb(px(PAGE_GAP))
            .child(page)
            .into_any_element()
    }

    fn request_render(&mut self, page_index: usize, scale: f32) {
        if self
            .pending_pages
            .get(&page_index)
            .is_some_and(|pending_scale| *pending_scale == scale)
        {
            return;
        }
        let Some(render_requests) = &self.render_requests else {
            return;
        };
        if render_requests
            .send(RenderRequest { page_index, scale })
            .is_ok()
        {
            self.pending_pages.insert(page_index, scale);
        }
    }

    fn set_zoom(&mut self, zoom: f32, cx: &mut Context<Self>) {
        let zoom = zoom.clamp(MIN_ZOOM, MAX_ZOOM);
        if zoom == self.zoom {
            return;
        }
        self.zoom = zoom;
        cx.notify();
    }

    fn zoom_in(&mut self, _: &ZoomIn, _: &mut Window, cx: &mut Context<Self>) {
        self.set_zoom(self.zoom * ZOOM_STEP, cx);
    }

    fn zoom_out(&mut self, _: &ZoomOut, _: &mut Window, cx: &mut Context<Self>) {
        self.set_zoom(self.zoom / ZOOM_STEP, cx);
    }

    fn reset_zoom(&mut self, _: &ResetZoom, _: &mut Window, cx: &mut Context<Self>) {
        self.set_zoom(MAX_ZOOM, cx);
    }

    fn handle_pinch(&mut self, event: &PinchEvent, _: &mut Window, cx: &mut Context<Self>) {
        self.set_zoom(self.zoom * (1.0 + event.delta), cx);
    }
}

fn describe_load_error(error: LoadPdfError) -> SharedString {
    match error {
        LoadPdfError::Decryption(_) => "Password-protected PDFs are not supported.".into(),
        LoadPdfError::Invalid => "This file is not a valid PDF.".into(),
    }
}

/// Runs on the render thread: parses the PDF once, then renders pages on request until the
/// view is dropped (which closes the request channel).
fn run_render_worker(
    bytes: Arc<Vec<u8>>,
    requests: mpsc::Receiver<RenderRequest>,
    results: async_mpsc::UnboundedSender<WorkerMessage>,
) {
    let pdf = match Pdf::new(bytes) {
        Ok(pdf) => pdf,
        Err(error) => {
            log::warn!("failed to parse PDF: {error:?}");
            results
                .unbounded_send(WorkerMessage::Failed(describe_load_error(error)))
                .ok();
            return;
        }
    };
    let pages = pdf.pages();
    let page_sizes = pages
        .iter()
        .map(|page| {
            let (width, height) = page.render_dimensions();
            size(width, height)
        })
        .collect();
    if results
        .unbounded_send(WorkerMessage::Loaded(page_sizes))
        .is_err()
    {
        return;
    }

    let cache = RenderCache::new();
    let interpreter_settings = InterpreterSettings::default();
    let render_settings = RenderSettings::default();

    while let Ok(first_request) = requests.recv() {
        // Requests pile up while scrolling quickly. Keep only the latest scale per page and
        // render the most recently requested pages first, since those are on screen.
        let mut batch: Vec<RenderRequest> = Vec::new();
        for request in std::iter::once(first_request).chain(requests.try_iter()) {
            batch.retain(|queued| queued.page_index != request.page_index);
            batch.push(request);
        }

        for request in batch.into_iter().rev() {
            let Some(page) = pages.get(request.page_index) else {
                continue;
            };
            let pixmap = hayro::render(
                page,
                &cache,
                &interpreter_settings,
                &render_settings,
                &PixmapSettings {
                    x_scale: request.scale,
                    y_scale: request.scale,
                    bg_color: WHITE,
                },
            );
            let image = match pixmap_to_render_image(pixmap) {
                Ok(image) => image,
                Err(error) => {
                    log::warn!("failed to render PDF page {}: {error}", request.page_index);
                    continue;
                }
            };
            let message = WorkerMessage::Rendered {
                page_index: request.page_index,
                scale: request.scale,
                image,
            };
            if results.unbounded_send(message).is_err() {
                return;
            }
        }
    }
}

fn pixmap_to_render_image(pixmap: hayro::vello_cpu::Pixmap) -> Result<Arc<RenderImage>> {
    let width = u32::from(pixmap.width());
    let height = u32::from(pixmap.height());
    // The background is opaque white, so premultiplied and straight alpha are identical.
    let mut pixels = pixmap.data_as_u8_slice().to_vec();
    // gpui expects BGRA.
    for pixel in pixels.chunks_exact_mut(4) {
        pixel.swap(0, 2);
    }
    let buffer = image::RgbaImage::from_raw(width, height, pixels)
        .ok_or_else(|| anyhow!("pixel buffer does not match {width}x{height}"))?;
    Ok(Arc::new(RenderImage::new(SmallVec::from_elem(
        image::Frame::new(buffer),
        1,
    ))))
}

impl EventEmitter<()> for PdfView {}

impl Focusable for PdfView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for PdfView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // The list's width is only known after it is laid out (and the list can't be asked
        // while it renders its items), so pages are sized from the previous frame's width.
        // When the width changes, render once more so the pages follow it.
        let viewport_width = self.list_state.viewport_bounds().size.width;
        if viewport_width != self.last_viewport_width {
            self.last_viewport_width = viewport_width;
            cx.on_next_frame(window, |_, _, cx| cx.notify());
        }
        let points_to_pixels = self.page_scale(viewport_width);
        if points_to_pixels != self.points_to_pixels {
            // Page heights change with the scale: measure them again, keeping the same page
            // at the top.
            let scroll_top = self.list_state.logical_scroll_top();
            self.points_to_pixels = points_to_pixels;
            self.list_state.reset(self.page_sizes.len());
            self.list_state.scroll_to(scroll_top);
        }

        let content = match &self.load_state {
            LoadState::Loading => div()
                .size_full()
                .flex()
                .items_center()
                .justify_center()
                .child(Label::new("Loading PDF…").color(Color::Muted))
                .into_any_element(),
            LoadState::Failed(message) => div()
                .size_full()
                .flex()
                .items_center()
                .justify_center()
                .child(Label::new(message.clone()).color(Color::Error))
                .into_any_element(),
            LoadState::Loaded => {
                let view = cx.entity().downgrade();
                list(self.list_state.clone(), move |page_index, window, cx| {
                    view.update(cx, |view, cx| view.render_page(page_index, window, cx))
                        .unwrap_or_else(|_| div().into_any_element())
                })
                .size_full()
                .into_any_element()
            }
        };

        div()
            .track_focus(&self.focus_handle)
            .key_context("PdfViewer")
            .on_action(cx.listener(Self::zoom_in))
            .on_action(cx.listener(Self::zoom_out))
            .on_action(cx.listener(Self::reset_zoom))
            .on_pinch(cx.listener(Self::handle_pinch))
            .size_full()
            .bg(cx.theme().colors().editor_background)
            .child(content)
    }
}

impl Item for PdfView {
    type Event = ();

    fn for_each_project_item(
        &self,
        cx: &App,
        f: &mut dyn FnMut(gpui::EntityId, &dyn project::ProjectItem),
    ) {
        f(self.pdf_item.entity_id(), self.pdf_item.read(cx))
    }

    fn tab_content_text(&self, _: usize, cx: &App) -> SharedString {
        self.pdf_item
            .read(cx)
            .abs_path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned().into())
            .unwrap_or_else(|| "PDF".into())
    }

    fn tab_tooltip_text(&self, cx: &App) -> Option<SharedString> {
        let abs_path = &self.pdf_item.read(cx).abs_path;
        Some(abs_path.compact().to_string_lossy().into_owned().into())
    }

    fn tab_icon(&self, _: &Window, cx: &App) -> Option<Icon> {
        let abs_path = &self.pdf_item.read(cx).abs_path;
        ItemSettings::get_global(cx)
            .file_icons
            .then(|| FileIcons::get_icon(abs_path, cx))
            .flatten()
            .map(Icon::from_path)
    }
}

impl ProjectItem for PdfView {
    type Item = PdfItem;

    fn for_project_item(
        _project: Entity<Project>,
        _pane: Option<&Pane>,
        item: Entity<Self::Item>,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        Self::new(item, cx)
    }

    fn for_broken_project_item(
        abs_path: &Path,
        is_local: bool,
        error: &anyhow::Error,
        window: &mut Window,
        cx: &mut App,
    ) -> Option<InvalidItemView> {
        Some(InvalidItemView::new(abs_path, is_local, error, window, cx))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A minimal one-page PDF (200 x 100 points) with a black square.
    fn minimal_pdf() -> Vec<u8> {
        let content = "0 0 0 rg 10 10 50 50 re f";
        let objects = [
            "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
            "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_string(),
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 100] /Contents 4 0 R >>".to_string(),
            format!(
                "<< /Length {} >>\nstream\n{content}\nendstream",
                content.len()
            ),
        ];
        let mut pdf = b"%PDF-1.4\n".to_vec();
        let mut offsets = Vec::new();
        for (index, object) in objects.iter().enumerate() {
            offsets.push(pdf.len());
            pdf.extend_from_slice(format!("{} 0 obj\n{object}\nendobj\n", index + 1).as_bytes());
        }
        let xref_offset = pdf.len();
        pdf.extend_from_slice(format!("xref\n0 {}\n", objects.len() + 1).as_bytes());
        pdf.extend_from_slice(b"0000000000 65535 f \n");
        for offset in offsets {
            pdf.extend_from_slice(format!("{offset:010} 00000 n \n").as_bytes());
        }
        pdf.extend_from_slice(
            format!(
                "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref_offset}\n%%EOF\n",
                objects.len() + 1
            )
            .as_bytes(),
        );
        pdf
    }

    fn run_worker(bytes: Vec<u8>, requests: Vec<RenderRequest>) -> Vec<WorkerMessage> {
        let (request_sender, request_receiver) = mpsc::channel();
        let (result_sender, result_receiver) = async_mpsc::unbounded();
        for request in requests {
            request_sender.send(request).expect("request channel open");
        }
        drop(request_sender);
        run_render_worker(Arc::new(bytes), request_receiver, result_sender);
        futures::executor::block_on(result_receiver.collect::<Vec<_>>())
    }

    #[test]
    fn test_pdf_extension() {
        assert!(is_pdf_path(Path::new("/tmp/paper.pdf")));
        assert!(is_pdf_path(Path::new("/tmp/PAPER.PDF")));
        assert!(!is_pdf_path(Path::new("/tmp/paper.txt")));
        assert!(!is_pdf_path(Path::new("/tmp/pdf")));
    }

    #[test]
    fn test_render_worker_renders_requested_page() {
        let messages = run_worker(
            minimal_pdf(),
            vec![RenderRequest {
                page_index: 0,
                scale: 2.0,
            }],
        );
        let [
            WorkerMessage::Loaded(page_sizes),
            WorkerMessage::Rendered { image, .. },
        ] = messages.as_slice()
        else {
            panic!("expected a load and a render message");
        };
        assert_eq!(page_sizes.as_slice(), &[size(200.0, 100.0)]);
        let image_size = image.size(0);
        assert_eq!(
            (i32::from(image_size.width), i32::from(image_size.height)),
            (400, 200)
        );
        let bytes = image.as_bytes(0).expect("one frame");
        // Bottom-left area (PDF origin) is the black square; top-right is white.
        let pixel_at = |x: usize, y: usize| {
            let start = (y * 400 + x) * 4;
            bytes[start..start + 4].to_vec()
        };
        assert_eq!(pixel_at(60, 160), vec![0, 0, 0, 255]);
        assert_eq!(pixel_at(350, 20), vec![255, 255, 255, 255]);
    }

    #[test]
    fn test_render_worker_reports_invalid_pdf() {
        let messages = run_worker(b"not a pdf".to_vec(), Vec::new());
        assert!(matches!(messages.as_slice(), [WorkerMessage::Failed(_)]));
    }

    #[test]
    fn test_render_worker_skips_missing_pages() {
        let messages = run_worker(
            minimal_pdf(),
            vec![RenderRequest {
                page_index: 5,
                scale: 1.0,
            }],
        );
        assert!(matches!(messages.as_slice(), [WorkerMessage::Loaded(_)]));
    }
}
