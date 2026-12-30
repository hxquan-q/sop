//! The kit's look with Lucide artwork in place of the CAD application's own icons.

use solidcraft_ui_kit::icons::{self, IconExtension, IconSet};

use crate::lucide::MASTERS;

static ICONS: IconSet = IconSet::extended(solidcraft_look::icons::DATA, IconExtension { masters: MASTERS, ..IconExtension::NONE });

pub fn install(ctx: &egui::Context) {
    icons::install(&ICONS);
    solidcraft_look::glyphs::install();
    solidcraft_look::themes::install();
    solidcraft_ui_egui::i18n::install();
    solidcraft_ui_egui::fonts::setup_fonts_for(ctx, "zh", "");
}

/// The program's own mark, for the window and the taskbar.
pub fn window_icon() -> Result<egui::IconData, String> {
    eframe::icon_data::from_png_bytes(include_bytes!("../assets/mark.png")).map_err(|error| error.to_string())
}

/// The pictures the window draws: the mark in the title bar and the ribbon's drawings, which come
/// in one row of square cells for a light ribbon and one for a dark.
pub struct Pictures {
    mark: egui::TextureHandle,
    ribbon: [egui::TextureHandle; 2],
}

const DRAWINGS: usize = 24;

impl Pictures {
    pub fn load(ctx: &egui::Context) -> Result<Self, String> {
        let load = |name: &str, png: &[u8]| {
            let icon = eframe::icon_data::from_png_bytes(png).map_err(|error| error.to_string())?;
            let size = [icon.width as usize, icon.height as usize];
            let image = egui::ColorImage::from_rgba_unmultiplied(size, &icon.rgba);
            Ok::<_, String>(ctx.load_texture(name, image, egui::TextureOptions::LINEAR.with_mipmap_mode(Some(egui::TextureFilter::Linear))))
        };
        Ok(Self {
            mark: load("bom-mark", include_bytes!("../assets/mark-small.png"))?,
            ribbon: [
                load("ribbon-light", include_bytes!("../assets/ribbon-light.png"))?,
                load("ribbon-dark", include_bytes!("../assets/ribbon-dark.png"))?,
            ],
        })
    }

    pub fn paint_mark(&self, painter: &egui::Painter, at: egui::Pos2) {
        let whole = egui::Rect::from_min_max(egui::Pos2::ZERO, egui::pos2(1.0, 1.0));
        painter.image(self.mark.id(), egui::Rect::from_center_size(at, egui::Vec2::splat(22.0)), whole, egui::Color32::WHITE);
    }

    /// Drawing `index` of the ribbon's row.
    pub fn paint(&self, painter: &egui::Painter, rect: egui::Rect, index: usize, dark: bool, strength: f32) {
        let cell = 1.0 / DRAWINGS as f32;
        let left = index as f32 * cell;
        let uv = egui::Rect::from_min_max(egui::pos2(left, 0.0), egui::pos2(left + cell, 1.0));
        painter.image(self.ribbon[usize::from(dark)].id(), rect, uv, egui::Color32::WHITE.gamma_multiply(strength));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_icon_parses() {
        for (id, _, svg) in MASTERS {
            if let Err(error) = ICONS.parse(svg) {
                panic!("{id}: {error}");
            }
            assert!(*id == "placeholder" || !ICONS.resolve(id).placeholder, "{id}");
        }
    }
}
