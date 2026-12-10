use egui::{Context, Id};

const EASING_SECS: f32 = 0.08;

fn flag_id() -> Id {
    Id::new("reduce_motion")
}

pub fn set(ctx: &Context, on: bool) {
    if ctx.data(|d| d.get_temp::<bool>(flag_id())) == Some(on) {
        return;
    }
    ctx.data_mut(|d| d.insert_temp(flag_id(), on));
    ctx.all_styles_mut(|s| s.animation_time = if on { 0.0 } else { EASING_SECS });
}

pub fn reduced(ctx: &Context) -> bool {
    ctx.data(|d| d.get_temp::<bool>(flag_id())).unwrap_or(false)
}
