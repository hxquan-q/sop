use solidcraft_theme::Tokens;
use solidcraft_ui_kit::{self as kit, FileView};

const NOTICES: &[(&str, &str)] = &[
    ("MIT", include_str!("../../../LICENSE-MIT")),
    ("Apache 2.0", include_str!("../../../LICENSE-APACHE")),
    ("原项目声明", include_str!("../../../NOTICE")),
    ("几何内核", include_str!("../../../solidcore/NOTICE")),
    ("untessellator-rs", include_str!("../../../crates/feature-mesh-fit/src/untessellator/LICENSE-MIT")),
    ("Untessellator", include_str!("../../../crates/feature-mesh-fit/src/untessellator/LICENSE-UNTESSELLATOR")),
    ("IBM Plex Mono", include_str!("../../../crates/look/fonts/ibm-plex-mono/OFL.txt")),
    ("IBM Plex Sans", include_str!("../../../crates/look/fonts/ibm-plex-sans/OFL.txt")),
    ("Adwaita Mono", include_str!("../../../crates/sketch/assets/fonts/drawing-symbols/OFL.txt")),
    ("Ubuntu", include_str!("../../../vendor/egui/crates/epaint_default_fonts/fonts/UFL.txt")),
    ("Hack", include_str!("../../../vendor/egui/crates/epaint_default_fonts/fonts/Hack-Regular.txt")),
    ("Noto Emoji", include_str!("../../../vendor/egui/crates/epaint_default_fonts/fonts/OFL.txt")),
    ("Emoji Icon Font", include_str!("../../../vendor/egui/crates/epaint_default_fonts/fonts/emoji-icon-font-mit-license.txt")),
    ("egui icons", include_str!("../../../vendor/egui/crates/epaint_default_fonts/fonts/egui-icons.txt")),
    ("Lucide 和 Feather 图标", include_str!("../LICENSE-LUCIDE.txt")),
    ("来源", "基于 SolidCraft 修改，非官方版本。物料读取与匹配代码来自 SOP Studio。"),
];
/// Its first two paragraphs introduce the original application, not a dependency.
const DEPENDENCIES: &str = include_str!("../../../THIRD-PARTY-LICENSES.txt");

/// The licences page, in the start page's own frame. True when the user leaves it.
pub fn show(ui: &mut egui::Ui) -> bool {
    let t = Tokens::get();
    let mut back = ui.input(|input| input.key_pressed(egui::Key::Escape));
    FileView::page(ui, |ui| {
        egui::Frame::new().inner_margin(t.space_24).show(ui, |ui| {
            ui.horizontal(|ui| {
                back |= kit::icon_action(ui, "返回", "arrow_left", true, false).clicked();
                FileView::section_title(ui, "开源许可");
            });
            ui.add_space(t.space_8);
            egui::ScrollArea::vertical().id_salt("notices").auto_shrink([false, false]).show(ui, |ui| {
                let mut notice = |title: &str, text: &str, skip: usize| {
                    kit::section(ui, title, title, false, |ui| {
                        for part in text.split("\n\n").skip(skip) {
                            ui.label(part);
                        }
                    });
                };
                for &(title, text) in NOTICES {
                    notice(title, text, 0);
                }
                notice("第三方依赖", DEPENDENCIES, 2);
            });
        });
    });
    back
}
