//! A GPU-drawn panel (AC-6): a gradient written straight to the window surface by a paint
//! callback, from 0 to 2 in linear light. On an HDR surface (Rgba16Float, extended linear sRGB)
//! the right half is brighter than white; on an SDR one it clamps. `draws` counts the frames the
//! callback really drew, so a script can tell a mode kept drawing.

use eframe::egui_wgpu::{self, CallbackTrait, RenderState, wgpu};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

const SHADER: &str = r#"
struct V { @builtin(position) p: vec4<f32>, @location(0) x: f32 };
@vertex fn vs(@builtin(vertex_index) i: u32) -> V {
    // one triangle covering the callback's viewport
    let u = vec2<f32>(f32((i << 1u) & 2u), f32(i & 2u));
    var v: V;
    v.p = vec4<f32>(u * 2.0 - 1.0, 0.0, 1.0);
    v.x = u.x;
    return v;
}
@fragment fn fs(v: V) -> @location(0) vec4<f32> {
    let g = clamp(v.x, 0.0, 1.0) * 2.0;
    return vec4<f32>(g, g * 0.8, g * 0.5, 1.0);
}
"#;

struct Pipeline(wgpu::RenderPipeline);

pub struct Gpu {
    pub draws: Arc<AtomicU64>,
    /// Frames the callback drew in the Secondary Display's window.
    pub draws_secondary: Arc<AtomicU64>,
}

/// Build the pipeline for the window surface's format and keep it in the renderer's resources.
pub fn setup(state: &RenderState) -> Gpu {
    let device = &state.device;
    let module =
        device.create_shader_module(wgpu::ShaderModuleDescriptor { label: Some("demo gradient"), source: wgpu::ShaderSource::Wgsl(SHADER.into()) });
    let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some("demo gradient"),
        layout: None,
        vertex: wgpu::VertexState { module: &module, entry_point: Some("vs"), compilation_options: Default::default(), buffers: &[] },
        fragment: Some(wgpu::FragmentState {
            module: &module,
            entry_point: Some("fs"),
            compilation_options: Default::default(),
            targets: &[Some(state.target_format.into())],
        }),
        primitive: wgpu::PrimitiveState::default(),
        depth_stencil: None,
        multisample: wgpu::MultisampleState::default(),
        multiview_mask: None,
        cache: None,
    });
    state.renderer.write().callback_resources.insert(Pipeline(pipeline));
    Gpu { draws: Arc::new(AtomicU64::new(0)), draws_secondary: Arc::new(AtomicU64::new(0)) }
}

struct Callback(Arc<AtomicU64>);

impl CallbackTrait for Callback {
    fn paint(&self, _: egui::PaintCallbackInfo, pass: &mut wgpu::RenderPass<'static>, resources: &egui_wgpu::CallbackResources) {
        let Some(Pipeline(p)) = resources.get() else { return };
        pass.set_pipeline(p);
        pass.draw(0..3, 0..1);
        self.0.fetch_add(1, Ordering::Relaxed);
    }
}

impl Gpu {
    pub fn paint(&self, ui: &mut egui::Ui, height: f32) {
        self.paint_counted(ui, height, &self.draws);
    }

    /// The same strip in the Secondary Display's window, counted apart.
    pub fn paint_secondary(&self, ui: &mut egui::Ui, height: f32) {
        self.paint_counted(ui, height, &self.draws_secondary);
    }

    /// The gradient (0 to 2 in linear light, so its right half is above SDR white on an HDR surface) and,
    /// at its end, a swatch egui paints as plain white: where the gradient is brighter than the swatch, the
    /// window really is showing more than SDR white.
    fn paint_counted(&self, ui: &mut egui::Ui, height: f32, counter: &Arc<AtomicU64>) {
        let (outer, _) = ui.allocate_exact_size(egui::vec2(ui.available_width(), height), egui::Sense::hover());
        let (rect, swatch) = outer.split_left_right_at_x(outer.right() - height * 2.0);
        ui.painter().add(egui_wgpu::Callback::new_paint_callback(rect, Callback(counter.clone())));
        ui.painter().rect_filled(swatch, 0.0, egui::Color32::WHITE);
    }
}

/// What the surface is: format, colour space, whether it is HDR.
pub fn describe(state: &RenderState) -> serde_json::Value {
    serde_json::json!({
        "format": format!("{:?}", state.target_format),
        "colorSpace": format!("{:?}", state.target_color_space),
        "hdrSurface": state.target_format == wgpu::TextureFormat::Rgba16Float,
        "displayHdr": state.display_hdr_info.read().as_ref().map(|i| format!("{i:?}")),
    })
}
