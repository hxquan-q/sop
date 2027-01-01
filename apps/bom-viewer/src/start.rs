use crate::{TITLE, viewer::Viewer};
use egui::{Key, Ui};
use solidcraft_theme::Tokens;
use solidcraft_ui_egui::{
    SolveApp,
    starting::{Poll, Worker},
};
use solidcraft_ui_kit::{self as kit, start_page as page};
use std::path::{Path, PathBuf};
use std::time::Duration;

pub(crate) mod previews;

const RECENT_LIMIT: usize = 6;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Input {
    Step,
    Bom,
    View,
    Book,
}

impl Input {
    pub(crate) fn of(path: &Path) -> Result<Self, &'static str> {
        let extension = path.extension().and_then(|s| s.to_str()).unwrap_or_default();
        match extension.to_ascii_lowercase().as_str() {
            "stp" | "step" => Ok(Self::Step),
            "xls" | "xlsx" => Ok(Self::Bom),
            "json" if path.file_stem().map(Path::new).and_then(Path::extension).is_some_and(|s| s.eq_ignore_ascii_case("view")) => Ok(Self::View),
            "json" if path.file_stem().map(Path::new).and_then(Path::extension).is_some_and(|s| s.eq_ignore_ascii_case("viewbook")) => Ok(Self::Book),
            "csv" => Err("当前物料清单仅支持 .xlsx/.xls"),
            _ => Err(solidcraft_ui_egui::tr!("viewer.book.invalid_input")),
        }
    }
}

pub(crate) fn drop_highlight(app: &mut SolveApp, ui: &Ui, view: egui::Rect) {
    let label = ui.input(|input| match input.raw.hovered_files.as_slice() {
        [] => None,
        [file] => Some(match file.path.as_deref().map(Input::of) {
            Some(Ok(Input::Step)) => "松开以打开图纸",
            Some(Ok(Input::Bom)) => "松开以关联物料清单",
            Some(Ok(Input::Book)) if app.home.open => "请先打开对应的 STEP 图纸",
            Some(Ok(Input::Book)) => solidcraft_ui_egui::tr!("viewer.book.import"),
            Some(Ok(Input::View)) if app.home.open => "请先打开对应的 STEP 图纸",
            Some(Ok(Input::View)) => "松开以载入视图",
            Some(Err(message)) => message,
            None => "松开以打开图纸、清单或视图",
        }),
        _ => Some("松开以打开图纸和物料清单"),
    });
    let Some(label) = label else { return };
    let t = Tokens::get();
    let rect = view.shrink(t.space_12);
    if !rect.is_positive() {
        return;
    }
    let painter = ui.painter().with_clip_rect(rect);
    painter.rect(rect, t.radius_lg, t.accent.gamma_multiply(0.08), (2.0, t.accent), egui::StrokeKind::Inside);
    let font = egui::FontId::proportional(t.font_body);
    let text = painter.layout(label.to_owned(), font, t.text, (rect.width() - t.space_24).max(1.0));
    let card = egui::Rect::from_center_size(rect.center(), text.size() + egui::vec2(t.space_24, t.space_16));
    painter.rect(card, t.radius_sm, t.panel, (1.0, t.accent), egui::StrokeKind::Inside);
    painter.galley(card.min + egui::vec2(t.space_12, t.space_8), text, t.text);
    app.register_viewer_overlay(rect);
}

/// A STEP file, and the BOM opened with it.
pub type Pair = (PathBuf, Option<PathBuf>);

fn settings(file: &str) -> Option<PathBuf> {
    std::env::var_os("LOCALAPPDATA").map(|dir| PathBuf::from(dir).join(crate::app_id()).join(file))
}

/// The window is dark while this file is there.
const DARK: &str = "dark";
const PREFS: &str = "prefs.json";

pub fn dark() -> bool {
    settings(DARK).is_some_and(|file| file.exists())
}

pub fn set_dark(dark: bool) -> std::io::Result<()> {
    let Some(file) = settings(DARK) else { return Ok(()) };
    if !dark {
        return std::fs::remove_file(file);
    }
    if let Some(dir) = file.parent() {
        std::fs::create_dir_all(dir)?;
    }
    solidcraft_engine::io::safe_write::write_atomic_no_follow(&file, &[])
}

fn read_prefs() -> serde_json::Map<String, serde_json::Value> {
    let Some(file) = settings(PREFS) else { return serde_json::Map::new() };
    let Some(path) = file.to_str() else { return serde_json::Map::new() };
    let Ok(bytes) = solidcraft_engine::io::vfs::read(path, 64 * 1024) else {
        return serde_json::Map::new();
    };
    serde_json::from_slice::<serde_json::Value>(&bytes).ok().and_then(|value| value.as_object().cloned()).unwrap_or_default()
}

fn write_pref(key: &str, value: serde_json::Value) -> std::io::Result<()> {
    let Some(file) = settings(PREFS) else { return Ok(()) };
    let mut map = read_prefs();
    map.insert(key.to_owned(), value);
    let bytes = serde_json::to_vec(&serde_json::Value::Object(map)).map_err(|error| std::io::Error::new(std::io::ErrorKind::InvalidData, error))?;
    if let Some(dir) = file.parent() {
        std::fs::create_dir_all(dir)?;
    }
    solidcraft_engine::io::safe_write::write_atomic_no_follow(&file, &bytes)
}

/// 360-degree free orbit is enabled by default for unconstrained assembly inspection.
pub fn free_orbit() -> bool {
    read_prefs().get("free_orbit").and_then(serde_json::Value::as_bool).unwrap_or(true)
}

pub fn set_free_orbit(free: bool) -> std::io::Result<()> {
    write_pref("free_orbit", serde_json::Value::Bool(free))
}

pub fn pinned_height() -> Option<f32> {
    let value = read_prefs().get("pinned_height").and_then(serde_json::Value::as_f64)? as f32;
    (value.is_finite() && value > 0.0).then_some(value)
}

pub fn set_pinned_height(height: f32) -> std::io::Result<()> {
    if !height.is_finite() || height <= 0.0 {
        return Ok(());
    }
    write_pref("pinned_height", serde_json::json!(height.round()))
}

#[derive(Default)]
pub struct Recent {
    pairs: Vec<Pair>,
    error: Option<String>,
    previews: previews::Previews,
    saving: Option<Worker<std::io::Result<()>>>,
    changed: bool,
}

impl Recent {
    fn file() -> Option<PathBuf> {
        settings("recent.json")
    }

    pub fn read() -> Self {
        let Some(file) = Self::file() else { return Self::default() };
        let path = file.to_str().ok_or_else(|| std::io::Error::from(std::io::ErrorKind::InvalidInput));
        match path.and_then(|path| solidcraft_engine::io::vfs::read(path, 4 << 20)) {
            Ok(bytes) => match serde_json::from_slice::<Vec<Pair>>(&bytes) {
                Ok(mut pairs) => {
                    pairs.truncate(RECENT_LIMIT);
                    Self { pairs, ..Self::default() }
                }
                Err(e) => Self { error: Some(format!("最近记录读取失败，{e}")), ..Self::default() },
            },
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Self::default(),
            Err(e) => Self { error: Some(format!("最近记录读取失败，{e}")), ..Self::default() },
        }
    }

    pub fn pair(&self, index: usize) -> Option<Pair> {
        self.pairs.get(index).cloned()
    }

    pub fn names(&self) -> impl Iterator<Item = String> {
        self.pairs.iter().map(|(step, bom)| match bom {
            Some(bom) => format!("{} · {}", name(step), name(bom)),
            None => name(step),
        })
    }

    pub fn remember(&mut self, pair: Pair, digest: String) {
        self.previews.opened(&pair.0, digest);
        self.pairs.retain(|old| *old != pair);
        self.pairs.insert(0, pair);
        self.pairs.truncate(RECENT_LIMIT);
        self.save();
    }

    fn save(&mut self) {
        self.previews.retain(&self.pairs);
        self.changed = true;
    }

    /// Keep replacement retries off the window thread and publish the newest list last.
    pub fn poll(&mut self, ctx: &egui::Context) -> bool {
        if let Some(worker) = &self.saving {
            let result = match worker.poll() {
                Poll::Running => {
                    ctx.request_repaint_after(Duration::from_millis(100));
                    return true;
                }
                Poll::Done(result) => result,
                Poll::Failed => Err(std::io::Error::other("最近记录写入线程已退出")),
            };
            self.saving = None;
            self.error = result.err().map(|error| format!("最近记录保存失败，{error}"));
        }
        if self.changed {
            self.changed = false;
            self.start_save(ctx);
        }
        self.saving.is_some()
    }

    fn start_save(&mut self, ctx: &egui::Context) {
        let Some(path) = Self::file() else { return };
        let pairs = self.pairs.clone();
        let save = move || -> std::io::Result<()> {
            if let Some(dir) = path.parent() {
                std::fs::create_dir_all(dir)?;
            }
            solidcraft_engine::io::safe_write::write_atomic_no_follow(&path, &serde_json::to_vec(&pairs)?)
        };
        match Worker::spawn("recent-list", ctx.clone(), save) {
            Ok(worker) => self.saving = Some(worker),
            Err(error) => self.error = Some(format!("最近记录保存失败，{error}")),
        }
    }
}

pub fn name(path: &Path) -> String {
    path.file_name().unwrap_or(path.as_os_str()).to_string_lossy().into_owned()
}

enum Action {
    Direct,
    Pair,
    Step,
    Bom,
    Open,
    Reset,
    Back,
    Recent(usize),
    Drawing(usize),
    Remove(usize),
    Forget,
    Theme,
}

fn rail(id: &'static str, label: &'static str, chosen: Action) -> page::RailItem<'static, Action> {
    let shortcut = if matches!(chosen, Action::Direct) { "Ctrl+O" } else { "" };
    page::RailItem::Entry(page::RailEntry { id: id.into(), label: label.into(), shortcut: shortcut.into(), selected: false, enabled: true, chosen })
}

impl Viewer {
    pub fn start(&mut self, app: &mut SolveApp, ui: &mut Ui) {
        let ready = self.step.is_some();
        let fresh = !ready && self.bom.is_none();
        let mut tiles = vec![
            page::Tile {
                id: "assembly-step".into(),
                icon: "design".into(),
                title: if fresh { "直接打开图纸" } else { "STEP 装配图" }.into(),
                hint: self.step.as_deref().map_or_else(|| "拖入 .stp 或 .step".into(), name).into(),
                primary: self.step.is_none(),
                chosen: if fresh { Action::Direct } else { Action::Step },
            },
            page::Tile {
                id: "assembly-bom".into(),
                icon: "sheet".into(),
                title: if fresh { "图纸与物料清单" } else { "生产物料清单" }.into(),
                hint: self.bom.as_deref().map_or_else(|| if fresh { "STEP + .xlsx / .xls".into() } else { ".xls · .xlsx".into() }, name).into(),
                primary: false,
                chosen: if fresh { Action::Pair } else { Action::Bom },
            },
        ];
        if ready {
            tiles.push(page::Tile {
                id: "assembly-go".into(),
                icon: "arrow_right".into(),
                title: "打开装配".into(),
                hint: "Enter".into(),
                primary: true,
                chosen: Action::Open,
            });
        }
        self.recent.prepare_previews(ui.ctx());
        let recent = self
            .recent
            .pairs
            .iter()
            .enumerate()
            .map(|(index, (step, bom))| {
                let thumbnail = self.recent.previews.art(ui.ctx(), step);
                let mut menu = Vec::new();
                if bom.is_some() {
                    menu.push((kit::Item::action("drawing-only", "仅打开图纸", "design"), Action::Drawing(index)));
                }
                menu.push((kit::Item::action("remove-pair", "从最近记录移除", "close"), Action::Remove(index)));
                page::Recent {
                    title: name(step).into(),
                    path: [bom.as_deref().map(name), step.parent().map(|dir| dir.display().to_string())]
                        .into_iter()
                        .flatten()
                        .collect::<Vec<_>>()
                        .join(" · ")
                        .into(),
                    when: "".into(),
                    kind: if bom.is_some() { "STEP + BOM" } else { "STEP" }.into(),
                    thumbnail,
                    thumbnail_failed: thumbnail.is_none(),
                    security: None,
                    chosen: Action::Recent(index),
                    menu,
                }
            })
            .collect();
        let mut actions =
            vec![rail("direct", "打开图纸", Action::Direct), rail("step", "选择装配图", Action::Step), rail("bom", "选择物料清单", Action::Bom)];
        if !fresh {
            actions.push(rail("reset", "清空选择", Action::Reset));
        }
        actions.push(page::RailItem::Separator);
        actions.push(rail("theme", if app.ui.dark { "浅色界面" } else { "深色界面" }, Action::Theme));
        if !self.recent.pairs.is_empty() || self.recent.error.is_some() {
            actions.push(rail("forget", "清空最近记录", Action::Forget));
        }
        let action = page::show(
            ui,
            page::Page {
                id: "assembly",
                name: TITLE.into(),
                title: "打开装配".into(),
                interactive: true,
                back: self.opened.then(|| page::Back {
                    template: "返回 {name}".into(),
                    document: app.session.doc.name.clone().into(),
                    shortcut: "Esc".into(),
                    chosen: Action::Back,
                    escape: true,
                }),
                rail: actions,
                hint: "".into(),
                error: (!self.error.is_empty())
                    .then_some(self.error.as_str())
                    .or(self.recent.error.as_deref())
                    .map(|error| page::PageError { message: error.into(), action: None }),
                body: page::Body::Start(Box::new(page::Start {
                    banner: None,
                    actions_title: if fresh { "打开方式" } else { "装配文件" }.into(),
                    actions: page::Tiles { grid: "inputs", tiles },
                    recent_title: "最近打开".into(),
                    recent_empty: "暂无记录".into(),
                    recent,
                    samples_title: "".into(),
                    samples: vec![],
                })),
            },
        );
        let enter = ready
            && !egui::Popup::is_any_open(ui.ctx())
            && !kit::Menu::any_open(ui.ctx())
            && ui.memory(|memory| memory.focused().is_none())
            && ui.input(|input| input.key_pressed(Key::Enter));
        match action {
            Some(Action::Direct) => self.pick_direct(ui.ctx()),
            Some(Action::Pair) => {
                self.pick("STEP 装配图", &["stp", "step"]);
                if self.step.is_some() {
                    self.pick("生产物料清单", &["xls", "xlsx"]);
                    if self.bom.is_some() {
                        self.load(ui.ctx());
                    }
                }
            }
            Some(Action::Step) => self.pick("STEP 装配图", &["stp", "step"]),
            Some(Action::Bom) => self.pick("生产物料清单", &["xls", "xlsx"]),
            Some(Action::Open) => self.load(ui.ctx()),
            Some(Action::Back) => app.home.open = false,
            Some(Action::Recent(index)) => {
                if let Some(pair) = self.recent.pair(index) {
                    self.open_pair(pair, None, ui.ctx());
                }
            }
            Some(Action::Drawing(index)) => {
                if let Some((drawing, _)) = self.recent.pair(index) {
                    self.open_pair((drawing, None), None, ui.ctx());
                }
            }
            Some(Action::Reset) => {
                self.step = None;
                self.bom = None;
                self.error.clear();
            }
            Some(Action::Remove(index)) => {
                self.recent.pairs.remove(index);
                self.recent.save();
            }
            Some(Action::Forget) => {
                self.recent.pairs.clear();
                self.recent.save();
            }
            Some(Action::Theme) => self.run_row(app, ui.ctx(), "dark"),
            None if enter => self.load(ui.ctx()),
            None => {}
        }
    }

    pub(crate) fn pick_direct(&mut self, ctx: &egui::Context) {
        if let Some(step) = rfd::FileDialog::new().add_filter("STEP 装配图", &["stp", "step"]).pick_file() {
            self.open_pair((step, None), None, ctx);
        }
    }

    fn pick(&mut self, label: &str, extensions: &[&str]) {
        if let Some(path) = rfd::FileDialog::new().add_filter(label, extensions).pick_file() {
            self.choose([path]);
        }
    }

    pub fn progress(&mut self, ui: &mut Ui) {
        let Some(job) = &self.loading else { return };
        self.recent.prepare_previews(ui.ctx());
        let preview = self.step.as_deref().and_then(|step| self.recent.previews.art(ui.ctx(), step));
        ui.ctx().request_repaint_after(Duration::from_millis(250));
        let t = Tokens::get();
        let (mut stage, phase, _) = job.progress.item().unwrap_or_else(|| ("读取装配".to_owned(), 0, 3));
        let work = job.progress.work().filter(|_| phase == 1);
        let elapsed = job.start.elapsed().as_secs();
        let elapsed = if elapsed < 60 { format!("{elapsed} 秒") } else { format!("{} 分 {:02} 秒", elapsed / 60, elapsed % 60) };
        let meter = match work {
            Some(("reading", done, total)) if done < total => {
                let mb = |bytes| bytes as f64 / 1_000_000.0;
                Some((format!("{:.1} / {:.1} MB", mb(done), mb(total)), done as f32 / total as f32))
            }
            Some(("converting", done, total)) if done < total => {
                if let Some((read, parts)) = job.progress.prepared_parts().filter(|(read, parts)| read < parts) {
                    Some((format!("{read} / {parts} 种零件"), read as f32 / parts as f32))
                } else {
                    Some((format!("{done} / {total} 个位置"), done as f32 / total as f32))
                }
            }
            Some(("converting", ..)) => {
                stage = "整理几何与装配关系".to_owned();
                None
            }
            _ => None,
        };
        let title = self.step.as_deref().map_or_else(|| TITLE.to_owned(), name);
        let mut steps = ["读取物料清单", "解析 STEP 装配", if self.bom.is_some() { "匹配物料与装配位置" } else { "整理零件清单" }];
        let phase = phase.min(steps.len() - 1);
        steps[phase] = &stage;
        let first = usize::from(self.bom.is_none() && phase > 0);
        let mut cancel = false;
        kit::FileView::page(ui, |ui| {
            let room = ui.available_rect_before_wrap();
            let width = (t.form_card_width * 2.0).min((room.width() - t.space_24).max(0.0));
            let column = egui::Rect::from_center_size(room.center(), egui::vec2(width, (t.space_24 * 10.0).min(room.height())));
            if let Some(art) = preview {
                previews::show_last(ui, column, room, art);
            }
            ui.scope_builder(egui::UiBuilder::new().max_rect(column), |ui| {
                kit::FileView::recent_list(ui, |ui| {
                    egui::Frame::NONE.inner_margin(t.space_24).show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.horizontal(|ui| {
                            let (icon, _) = ui.allocate_exact_size(egui::Vec2::splat(t.space_24), egui::Sense::hover());
                            self.art.paint_mark(ui.painter(), icon.center());
                            ui.add_space(t.space_8);
                            ui.add(egui::Label::new(egui::RichText::new(title).size(t.font_intro).strong().color(t.form_ink)).truncate());
                        });
                        ui.add_space(t.space_16);
                        kit::steps(ui, "assembly-steps", &steps[first..], phase - first, meter.as_ref().map(|(count, _)| count.as_str()));
                        ui.add_space(t.space_12);
                        if let Some((_, fraction)) = meter {
                            kit::progress(ui, "assembly-import", fraction);
                        } else {
                            ui.add_space(t.space_6);
                        }
                        ui.add_space(t.space_16);
                        ui.horizontal(|ui| {
                            kit::FileView::detail(ui, &format!("已用 {elapsed}"));
                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                cancel = kit::button(ui, "取消", kit::Button::Normal).clicked();
                            });
                        });
                    });
                });
            });
        });
        if cancel {
            self.cancel();
        }
    }
}
