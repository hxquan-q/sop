use solidcraft_ui_egui::SolveApp;
use solidcraft_ui_kit::ribbon::TabButton;
use sop_model::ViewerSnapshot;

use super::Viewer;

pub(super) struct Comparison {
    other: ViewerSnapshot,
    showing_a: bool,
}

impl Viewer {
    pub(super) fn comparison_label(&self) -> &'static str {
        match &self.comparison {
            None => "暂存为视图 A",
            Some(pair) if pair.showing_a => "切换到视图 B",
            Some(_) => "切换到视图 A",
        }
    }

    pub(super) fn can_compare(&self, app: &SolveApp) -> bool {
        self.source.is_some()
            && !app.home.open
            && !app.is_loading_parts()
            && !app.viewport.picking_part()
            && !self.editing()
            && self.picture.is_none()
            && app.dialog.is_none()
            && app.session.section.is_empty()
            && app.session.pending_moves.is_empty()
    }

    pub(super) fn compare_view(&mut self, app: &mut SolveApp) {
        if !self.can_compare(app) {
            return;
        }
        let current = match self.snapshot(app) {
            Ok(view) => view,
            Err(message) => return app.set_status(message, true),
        };
        let Some(mut pair) = self.comparison.take() else {
            self.comparison = Some(Comparison { other: current, showing_a: false });
            return;
        };
        match self.restore_view(app, &pair.other) {
            Ok(()) => {
                pair.other = current;
                pair.showing_a = !pair.showing_a;
            }
            Err(message) => app.set_status(message, true),
        }
        self.comparison = Some(pair);
    }

    pub(crate) fn quick_actions(&self, app: &SolveApp, width: f32) -> Vec<TabButton<'static>> {
        let mut actions = Vec::new();
        if width >= 650.0 {
            let loaded = self.source.as_ref().is_some_and(|source| source.bom.is_some());
            let ready = (!self.editing() && !app.is_loading_parts() && self.picture.is_none()).then_some(()).ok_or("当前操作未结束");
            actions.push(TabButton { id: "bom.change", label: if loaded { "更换清单" } else { "关联清单" }, ready });
        }
        if width >= 460.0 {
            let ready = self.can_compare(app).then_some(()).ok_or("当前视图不可暂存");
            actions.push(TabButton { id: "view.compare", label: self.comparison_label(), ready });
            if self.comparison.is_some() {
                actions.push(TabButton { id: "view.end_compare", label: "结束对比", ready: Ok(()) });
            }
        }
        if width >= 760.0 {
            actions.push(TabButton { id: "dark", label: if app.ui.dark { "浅色界面" } else { "深色界面" }, ready: Ok(()) });
        }
        actions
    }
}
