#![forbid(unsafe_code)]
#![cfg_attr(target_os = "windows", windows_subsystem = "windows")]

mod art;
mod blocks;
mod display;
mod import;
mod lucide;
mod obf;
mod panel;
mod review;
mod ribbon;
mod start;
mod viewbook;
mod viewer;

use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use eframe::egui_wgpu::RenderState;
use solidcraft_ui_egui::starting::{Poll, Worker};
use solidcraft_ui_egui::{SolveApp, WgpuBuilt, gpu::DeviceTessellation, prefs, window_chrome};
use solidcraft_viewport::StandardView;

use viewer::Viewer;

// A side-by-side trial must not update a production workbench, view book, or review record.
const PREVIEW: bool = option_env!("BOM_VIEWER_WORKBENCH_PREVIEW").is_some();
const TITLE: &str = if PREVIEW { "BOM 装配查看器 · 工作台预览" } else { "BOM 装配查看器" };

pub(crate) fn app_id() -> &'static str {
    if PREVIEW { obf::obf_str!(0x52, "BomWorkbenchPreview") } else { obf::obf_str!(0x43, "BomDesktop") }
}

#[cfg(all(windows, feature = "fast-alloc"))]
#[global_allocator]
static ALLOCATOR: mimalloc::MiMalloc = mimalloc::MiMalloc;

/// The view bar without the slots that need a picked face or edit the model.
const VIEW_BAR: [&str; 5] = ["orbit", "pan", "zoom", "separator", "fit"];

struct GpuJob {
    worker: Worker<WgpuBuilt>,
    #[cfg(feature = "bench-view")]
    _gpu: solidcraft_engine::profile::Span,
}

/// The window: SolidCraft's own shell, drawing [`Viewer`] where its modelling tools were.
struct Host {
    shell: Box<SolveApp>,
    viewer: Rc<RefCell<Viewer>>,
    gpu_job: Option<GpuJob>,
    closing: Option<Closing>,
    close_after_picture: bool,
    display: display::DisplayCache,
    cache_clear_job: Option<Worker<Result<(usize, u64), String>>>,
    device_tess: DeviceTessellation,
    #[cfg(feature = "bench-view")]
    probe: Option<viewer::bench::Probe>,
}

impl Host {
    fn new(cc: &eframe::CreationContext<'_>) -> Result<Self, String> {
        let viewer = Rc::new(RefCell::new(Viewer::new(art::Pictures::load(&cc.egui_ctx)?)));
        let mut shell = Box::new(SolveApp::from_session(Default::default(), Default::default()));
        shell.preferences.language = "zh".into();
        shell.ui.dark = start::dark();
        shell.ui.ground_shadow = true;
        shell.preferences.theme = if shell.ui.dark { "dark" } else { "light" }.into();
        shell.preferences.navigation.choose_preset(prefs::nav_preset(prefs::OPENSCAD_NAV));
        crate::viewer::apply_orbit_style(&mut shell, start::free_orbit());
        shell.preferences.navigation_bar.slots = VIEW_BAR.map(str::to_owned).to_vec();
        shell.home.open = true;
        let mut host = Self {
            shell,
            viewer,
            gpu_job: None,
            closing: None,
            close_after_picture: false,
            display: display::DisplayCache::default(),
            cache_clear_job: None,
            device_tess: DeviceTessellation::default(),
            #[cfg(feature = "bench-view")]
            probe: viewer::bench::Probe::from_env(),
        };
        solidcraft_engine::configure_read_only_imports(env!("SOLIDCRAFT_COMMIT"));
        solidcraft_engine::io::set_evaluation_source(env!("SOLIDCRAFT_EVALUATION_SOURCE"));
        // doc.open caches the checked model. A second store for STEP features inside designs
        // would also integrate the mass of every placed copy and encode the assembly again.
        if let Some(dir) = std::env::var_os("LOCALAPPDATA") {
            let dir = PathBuf::from(dir).join(app_id()).join(obf::obf_str!(0x17, "cache"));
            solidcraft_engine::io::ImportCache::set_viewer_directory(&dir);
            solidcraft_engine::use_import_cache_dir(dir.clone());
            if let Err(error) = std::thread::Builder::new().name(obf::obf_str!(0x29, "viewer-cache").into()).spawn(move || {
                let root = solidcraft_engine::io::ImportCache::new(dir);
                if let Err(error) = root.prune_other_builds_now() {
                    solidcraft_engine::note!("viewer cache: {error}");
                }
                if let Err(error) = root.within("display").prune_other_builds_now() {
                    solidcraft_engine::note!("viewer display cache: {error}");
                }
            }) {
                solidcraft_engine::note!("viewer cache: {error}");
            }
        }
        host.prepare_gpu(cc.wgpu_render_state.as_ref().ok_or("未能初始化图形设备")?, &cc.egui_ctx);
        Ok(host)
    }

    fn prepare_gpu(&mut self, gpu: &RenderState, ctx: &egui::Context) {
        #[cfg(feature = "bench-view")]
        let _gpu = solidcraft_engine::profile::span("desktop", "viewer.gpu");
        self.shell.custom_titlebar = true;
        self.shell.set_viewer(self.viewer.clone());
        let gpu_meshing = !self.shell.cpu_meshing;
        let depth = solidcraft_viewport_gpu::depth_format(&gpu.device, true);
        let depth_bits = if depth == eframe::wgpu::TextureFormat::Depth32FloatStencil8 { 32 } else { 24 };
        let supported = solidcraft_ui_egui::gpu::supported_msaa_samples(&gpu.adapter, &gpu.device, gpu.target_format, Some(depth));
        let samples = solidcraft_ui_egui::gpu::scene_samples(gpu.adapter.get_info().backend, 4, &supported);
        #[cfg(feature = "bench-view")]
        if let Some(probe) = &mut self.probe {
            probe.device(gpu);
        }
        let build = move |rs: &RenderState| SolveApp::build_wgpu_split(rs, depth_bits, 8, samples, gpu_meshing);
        // OpenGL shares one context with the window's paint.
        if gpu.adapter.get_info().backend != eframe::wgpu::Backend::Gl {
            let rs = gpu.clone();
            match Worker::spawn("viewport pipelines", ctx.clone(), move || build(&rs)) {
                Ok(worker) => {
                    self.shell.viewport.gpu_preparing = true;
                    self.gpu_job = Some(GpuJob {
                        worker,
                        #[cfg(feature = "bench-view")]
                        _gpu,
                    });
                    return;
                }
                Err(error) => solidcraft_engine::note!("viewport pipelines: no worker ({error}), compiling on the window thread"),
            }
        }
        self.adopt_gpu(gpu, build(gpu));
    }

    fn adopt_gpu(&mut self, gpu: &RenderState, built: WgpuBuilt) {
        self.shell.adopt_wgpu(gpu, built);
        self.device_tess = DeviceTessellation::installed(&self.shell);
        self.select_mesh_path();
    }

    fn poll_gpu(&mut self, ctx: &egui::Context, frame: &eframe::Frame) {
        let Some(job) = &self.gpu_job else { return };
        match (job.worker.poll(), frame.wgpu_render_state()) {
            (Poll::Running, _) => {
                // A worker that panics never sends its repaint request.
                ctx.request_repaint_after(Duration::from_millis(100));
                return;
            }
            (Poll::Done(built), Some(gpu)) => self.adopt_gpu(gpu, built),
            (Poll::Done(_), None) | (Poll::Failed, _) => self.gpu_failed(),
        }
        self.gpu_job = None;
    }

    fn poll_cache_clear(&mut self, ctx: &egui::Context) {
        if let Some(worker) = &self.cache_clear_job {
            match worker.poll() {
                Poll::Running => {
                    ctx.request_repaint_after(Duration::from_millis(100));
                    return;
                }
                Poll::Done(Ok((0, _))) => self.shell.set_status("本地缓存已为空".to_owned(), false),
                Poll::Done(Ok((count, bytes))) => {
                    let mib = bytes as f64 / (1024.0 * 1024.0);
                    self.shell.set_status(format!("已清空 {count} 项本地缓存（释放 {mib:.1} MB）"), false);
                }
                Poll::Done(Err(error)) => self.shell.set_status(format!("本地缓存清理失败：{error}"), true),
                Poll::Failed => self.shell.set_status("本地缓存清理线程异常".to_owned(), true),
            }
            self.cache_clear_job = None;
            self.viewer.borrow_mut().set_clearing_cache(false);
        }
        if self.viewer.borrow_mut().take_clear_cache_request() {
            let display = std::mem::take(&mut self.display);
            match Worker::spawn("clear-cache", ctx.clone(), move || {
                display.finish();
                display::clear_caches()
            }) {
                Ok(worker) => {
                    self.cache_clear_job = Some(worker);
                    self.viewer.borrow_mut().set_clearing_cache(true);
                    self.shell.set_status("正在清理本地缓存".to_owned(), false);
                }
                Err(error) => self.shell.set_status(format!("本地缓存清理失败：{error}"), true),
            }
        }
    }

    fn select_mesh_path(&mut self) {
        // A cached reference already contains the full Normal mesh.
        self.device_tess.select(&mut self.shell, self.display.restored == 0);
    }

    fn gpu_failed(&mut self) {
        if self.shell.is_clean() {
            self.shell.show_clean(false);
        }
        self.shell.home.open = true;
        self.shell.gpu_unavailable();
        let mut viewer = self.viewer.borrow_mut();
        viewer.cancel();
        viewer.opened = false;
        viewer.error = self.shell.tr_by_id("starting.view_unavailable").to_owned();
    }

    fn open(&mut self, loaded: import::Loaded, frame: &eframe::Frame) {
        if frame.wgpu_render_state().is_none() || self.shell.viewport.gpu_unavailable {
            self.gpu_failed();
            return;
        }
        let (session, report, materials, display) = match loaded {
            import::Loaded::Assembly { session, report, materials, display } => (session, report, materials, display),
            import::Loaded::Materials(materials) => {
                self.viewer.borrow_mut().replace_materials(&mut self.shell, materials);
                return;
            }
        };
        #[cfg(feature = "bench-view")]
        if let Some(probe) = &mut self.probe {
            probe.loaded(&report, display.restored);
        }
        if !self.shell.take_viewer_session(*session) {
            if let Some((error, ..)) = &self.shell.status {
                self.viewer.borrow_mut().load_failed(error.clone());
            }
            return;
        }
        // This host owns one design. Drop slot zero too, even when the new design opens isolated.
        if let Some(gpu) = frame.wgpu_render_state()
            && let Some(renderer) = gpu.renderer.write().callback_resources.get_mut::<solidcraft_viewport_gpu::view::Renderer>()
        {
            renderer.retain_views(&[]);
        }
        self.display = display;
        self.select_mesh_path();
        self.shell.cam.set_view(StandardView::Iso);
        {
            #[cfg(feature = "bench-view")]
            let _fit = solidcraft_engine::profile::span("desktop", "viewer.fit");
            self.shell.open_in_steps();
            self.viewer.borrow_mut().adopt(&mut self.shell, materials, Some(report));
        }
        #[cfg(feature = "bench-view")]
        if let Some(probe) = &mut self.probe {
            probe.adopted();
        }
    }
}

impl eframe::App for Host {
    fn logic(&mut self, ctx: &egui::Context, frame: &mut eframe::Frame) {
        // File drops and startup view books are handled before the shell enters its UI language scope.
        let _language = solidcraft_ui_text::scope(&self.shell.preferences.language);
        let requested = ctx.input(|i| i.viewport().close_requested());
        let saving = self.viewer.borrow().saving_picture();
        let saved = self.viewer.borrow_mut().poll_picture_write(&mut self.shell, ctx);
        if self.closing.is_none() && ready_to_close(ctx, &mut self.close_after_picture, requested, saving, saved) {
            // A batch has now restored the working view, even if Close was requested during the first image.
            self.viewer.borrow_mut().flush_workspace(&mut self.shell);
            #[cfg(feature = "bench-view")]
            viewer::bench::shutdown("close-requested");
            self.shell.viewport.stop_viewer_work();
            self.viewer.borrow_mut().cancel();
            let display = std::mem::take(&mut self.display);
            match Closing::start(display, ctx.clone()) {
                Ok(closing) => {
                    self.closing = Some(closing);
                    if !requested {
                        ctx.send_viewport_cmd(egui::ViewportCommand::Visible(false));
                    }
                }
                Err(error) => {
                    solidcraft_engine::note!("关闭时无法等待导入缓存：{error}");
                    return;
                }
            }
        }
        let saving_recent = self.viewer.borrow_mut().recent.poll(ctx);
        if let Some(closing) = &self.closing {
            closing.poll(ctx, saving_recent);
            return;
        }
        self.poll_cache_clear(ctx);
        self.poll_gpu(ctx, frame);
        #[cfg(feature = "bench-view")]
        if self.probe.is_some()
            && let Some(target) = &mut self.shell.viewport.gpu
            && target.edges
            && std::env::var_os("BOM_BENCH_DIRECT_EDGES").is_some()
        {
            target.edges = false;
        }
        let dropped = ctx.input_mut(|input| std::mem::take(&mut input.raw.dropped_files));
        let loaded = {
            let mut viewer = self.viewer.borrow_mut();
            if !dropped.is_empty() {
                viewer.drop_files(&mut self.shell, ctx, dropped.iter().map(|file| file.path().to_owned()));
            }
            viewer.poll()
        };
        if let Some(loaded) = loaded {
            self.open(loaded, frame);
        }
        {
            let mut viewer = self.viewer.borrow_mut();
            if let Some(error) = self.shell.take_viewer_upload_error() {
                viewer.upload_failed(&mut self.shell, error);
            }
            viewer.follow(&mut self.shell, ctx);
        }
        self.shell.logic(ctx);
        #[cfg(feature = "bench-view")]
        if let Some(probe) = &mut self.probe {
            probe.observe(frame.wgpu_render_state());
            probe.frame(&mut self.viewer.borrow_mut(), &mut self.shell, ctx);
        }
    }

    fn raw_input_hook(&mut self, ctx: &egui::Context, raw: &mut egui::RawInput) {
        window_chrome::collapse_pointer_motion(ctx, raw);
        window_chrome::release_press_taken_by_os(ctx, raw);
        window_chrome::release_stale_input(ctx, raw);
        window_chrome::reapply_cursor_on_return(ctx, raw);
        if !self.shell.viewport.gpu_unavailable {
            self.viewer.borrow().hold_pointer(raw);
        }
        #[cfg(feature = "bench-view")]
        if let Some(probe) = &mut self.probe {
            raw.events.clear();
            probe.input(raw);
        }
        self.shell.raw_input_hook(raw);
    }

    fn ui(&mut self, ui: &mut egui::Ui, _: &mut eframe::Frame) {
        if self.closing.is_some() {
            return;
        }
        #[cfg(feature = "bench-view")]
        let _frame = solidcraft_engine::profile::span("desktop", "viewer.ui");
        self.shell.ui(ui);
        if !self.shell.viewport.gpu_unavailable {
            // The picture must use this frame's placement, section, annotations and locator.
            self.viewer.borrow_mut().take_picture(&mut self.shell, ui.ctx());
        }
        self.display.after_frame(&self.shell);
    }

    fn on_exit(&mut self) {
        #[cfg(feature = "bench-view")]
        viewer::bench::shutdown("native-exit");
        if let Some(job) = self.gpu_job.take()
            && !job.worker.wait(Duration::from_secs(10))
        {
            solidcraft_engine::note!("viewport pipelines still compiling as the viewer closed");
        }
        #[cfg(feature = "bench-view")]
        viewer::bench::shutdown("gpu-worker-finished");
    }
}

fn main() -> eframe::Result {
    #[cfg(feature = "bench-view")]
    viewer::bench::begin();
    solidcraft_engine::kernel::start();
    solidcraft_engine::kernel::rigor::follow_designs();
    let mut options = native_options().map_err(|error| eframe::Error::AppCreation(error.into()))?;
    #[cfg(feature = "bench-view")]
    if std::env::var_os("BOM_BENCH_DIR").is_some() {
        options.viewport = options.viewport.with_active(false);
        if let Ok(size) = std::env::var("BOM_BENCH_SIZE")
            && let Some((w, h)) = size.split_once('x')
            && let (Ok(w), Ok(h)) = (w.parse::<u16>(), h.parse::<u16>())
        {
            options.viewport = options.viewport.with_maximized(false).with_inner_size([f32::from(w), f32::from(h)]);
        }
    }
    if let eframe::egui_wgpu::WgpuSetup::CreateNew(setup) = &mut options.wgpu_options.wgpu_setup {
        setup.instance_descriptor.backend_options.dx12.shader_compiler = solidcraft_viewport_gpu::dx12_compiler();
        let base = setup.device_descriptor.clone();
        setup.device_descriptor = Arc::new(move |adapter| {
            let mut request = solidcraft_viewport_gpu::window_device_request(adapter, base(adapter));
            #[cfg(feature = "bench-view")]
            if std::env::var_os("BOM_BENCH_NO_INDIRECT").is_some() {
                return request;
            }
            request.required_features |= solidcraft_viewport_gpu::depth_features(adapter);
            request
        });
    }
    let result = eframe::run_native(
        TITLE,
        options,
        Box::new(|cc| {
            art::install(&cc.egui_ctx);
            let host = Host::new(cc)?;
            let mut args = std::env::args_os().skip(1);
            if let Some(step) = args.next() {
                let step = std::path::absolute(step)?;
                let bom = args.next().map(std::path::absolute).transpose()?;
                let mut query = args.next().and_then(|query| query.into_string().ok());
                let book = if query.as_deref() == Some("--viewbook") {
                    query = None;
                    Some(std::path::absolute(args.next().ok_or("缺少视图册文件")?)?)
                } else {
                    None
                };
                let mut viewer = host.viewer.borrow_mut();
                viewer.open_pair((step, bom), query, &cc.egui_ctx);
                if let Some(book) = book {
                    viewer.queue_book(book)
                }
            }
            Ok(Box::new(host))
        }),
    );
    #[cfg(feature = "bench-view")]
    viewer::bench::shutdown("native-return");
    if let Err(error) = &result {
        rfd::MessageDialog::new().set_level(rfd::MessageLevel::Error).set_title(TITLE).set_description(format!("无法启动：{error}")).show();
    }
    result
}

// Closing hides the window while checked caches finish writing; persisting window geometry
// at exit on Windows records the hidden window as (-32000, -32000, 0x0) and shrinks the next launch.
fn native_options() -> Result<eframe::NativeOptions, String> {
    Ok(eframe::NativeOptions {
        viewport: window_chrome::viewport(TITLE, app_id(), true).with_icon(art::window_icon()?).with_inner_size([1440.0, 900.0]).with_maximized(true),
        persist_window: false,
        ..Default::default()
    })
}

// Keep drawing through the GPU readback and writing the user's PNG. A failed or
// cancelled save leaves the window open with the error instead of hiding it.
fn ready_to_close(ctx: &egui::Context, waiting: &mut bool, requested: bool, saving: bool, saved: bool) -> bool {
    if requested && saving && !saved {
        ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
        *waiting = true;
        return false;
    }
    if *waiting && (!saving || saved) {
        *waiting = false;
        return saved || requested;
    }
    requested
}

// run_native retains winit's event window on this thread. Keep dispatching its messages
// until the checked import is on disk, even after the viewer itself disappears.
struct Closing {
    done: std::sync::mpsc::Receiver<()>,
    deadline: Instant,
}

impl Closing {
    fn start(display: display::DisplayCache, ctx: egui::Context) -> std::io::Result<Self> {
        let (send, done) = std::sync::mpsc::sync_channel(1);
        std::thread::Builder::new().name("finish-imports".into()).spawn(move || {
            solidcraft_engine::kernel::finish_kept_imports();
            #[cfg(feature = "bench-view")]
            viewer::bench::shutdown("kernel-finished");
            solidcraft_engine::wait_for_kept_imports();
            #[cfg(feature = "bench-view")]
            viewer::bench::shutdown("checked-model-finished");
            #[cfg(feature = "bench-view")]
            viewer::bench::close_profile();
            display.finish();
            #[cfg(feature = "bench-view")]
            viewer::bench::shutdown("display-finished");
            let _ = send.send(());
            ctx.request_repaint();
        })?;
        Ok(Self { done, deadline: Instant::now() + Duration::from_secs(120) })
    }

    fn poll(&self, ctx: &egui::Context, saving_recent: bool) {
        use egui::ViewportCommand::{CancelClose, Close, Visible};
        let requested = ctx.input(|i| i.viewport().close_requested());
        if saving_recent || matches!(self.done.try_recv(), Err(std::sync::mpsc::TryRecvError::Empty)) {
            let left = self.deadline.saturating_duration_since(Instant::now());
            if !left.is_zero() {
                if requested {
                    ctx.send_viewport_cmd(CancelClose);
                    ctx.send_viewport_cmd(Visible(false));
                    #[cfg(feature = "bench-view")]
                    viewer::bench::shutdown("hide-requested");
                }
                ctx.request_repaint_after(left.min(Duration::from_millis(200)));
                return;
            }
            // Each store publishes by atomic replacement. A slow write can be left for the next open.
            solidcraft_engine::note!("关闭时导入缓存尚未写完");
            #[cfg(feature = "bench-view")]
            viewer::bench::shutdown("cache-timeout");
        }
        if !requested {
            ctx.send_viewport_cmd(Close);
            ctx.request_repaint();
        }
    }
}

#[test]
fn closing_during_readback_waits_for_publication_and_stays_open_on_error() {
    let ctx = egui::Context::default();
    let mut waiting = false;
    let mut commands = ctx.run_logic(&Default::default(), |ctx| {
        assert!(!ready_to_close(ctx, &mut waiting, true, true, false));
    });
    assert_eq!(commands.viewport_commands.remove(&egui::ViewportId::ROOT).unwrap(), [egui::ViewportCommand::CancelClose]);
    assert!(!ready_to_close(&ctx, &mut waiting, false, true, false));
    assert!(!ready_to_close(&ctx, &mut waiting, false, false, false));
    assert!(!waiting);
    assert!(!ready_to_close(&ctx, &mut waiting, false, true, true));
    waiting = true;
    assert!(ready_to_close(&ctx, &mut waiting, false, true, true));
    assert!(!waiting);
}

#[test]
fn closing_keeps_dispatching_until_the_cache_finishes_or_times_out() {
    use egui::ViewportCommand::{CancelClose, Close, Visible};
    let ctx = egui::Context::default();
    let commands = |closing: &Closing, requested: bool| {
        let mut input = egui::RawInput::default();
        if requested {
            input.viewports.get_mut(&egui::ViewportId::ROOT).unwrap().events.push(egui::ViewportEvent::Close);
        }
        let mut out = ctx.run_logic(&input, |ctx| closing.poll(ctx, false));
        out.viewport_commands.remove(&egui::ViewportId::ROOT).unwrap_or_default()
    };
    let (send, done) = std::sync::mpsc::sync_channel(1);
    let mut closing = Closing { done, deadline: Instant::now() + Duration::from_secs(120) };
    assert_eq!(commands(&closing, true), [CancelClose, Visible(false)]);
    assert!(commands(&closing, false).is_empty());
    closing.deadline = Instant::now();
    assert_eq!(commands(&closing, false), [Close]);
    closing.deadline += Duration::from_secs(120);
    send.send(()).unwrap();
    assert_eq!(commands(&closing, false), [Close]);
    drop(send);
    assert!(commands(&closing, true).is_empty());
}

#[test]
fn import_cache_has_an_evaluation_source() {
    assert_ne!(env!("SOLIDCRAFT_EVALUATION_SOURCE"), "unknown");
}

#[test]
fn native_options_never_persist_hidden_close_geometry() {
    let options = native_options().unwrap();
    assert!(!options.persist_window);
    assert_eq!(options.viewport.maximized, Some(true));
}
