
use crate::LccApp;
use crate::icons::Icon;
use crate::module::{ModuleId, PanelId};
use crate::state::RightPanel;

pub fn strip_declared(module: ModuleId) -> &'static [PanelId] {
    match module {
        ModuleId::Develop => &[PanelId::Edit, PanelId::Crop, PanelId::Remove, PanelId::RedEye, PanelId::Masking, PanelId::Profiles, PanelId::Reset],
        _ => &[],
    }
}

pub fn strip_panels(app: &LccApp) -> Vec<PanelId> {
    let mut out = strip_panels_all(app);
    out.retain(|p| !app.ui.hidden_panels.contains(p));
    out
}

pub fn strip_panels_all(app: &LccApp) -> Vec<PanelId> {
    let declared = strip_declared(app.ui.module);
    let mut out: Vec<PanelId> = app.ui.panel_order.iter().copied().filter(|p| declared.contains(p)).collect();
    for p in declared {
        if !out.contains(p) {
            out.push(*p);
        }
    }
    out
}

pub(crate) fn entry(p: PanelId) -> Option<(&'static str, Icon, RightPanel, &'static str, bool)> {
    use crate::module::PanelId as P;
    Some(match p {
        P::Edit => ("edit", Icon::Sliders, RightPanel::Edit, "Edit", true),
        P::Crop => ("crop", Icon::Crop, RightPanel::Crop, "Crop & Rotate", true),
        P::Remove => ("remove", Icon::Eraser, RightPanel::Remove, "Remove", true),
        P::Masking => ("masking", Icon::Mask, RightPanel::Masking, "Masking", true),
        P::RedEye => ("redeye", Icon::RedEye, RightPanel::RedEye, "Red Eye", true),
        P::Versions => ("versions", Icon::Versions, RightPanel::Versions, "Versions (Shift+V)", true),
        P::Activity => ("activity", Icon::Activity, RightPanel::Activity, "History & Activity", false),
        _ => return None,
    })
}
