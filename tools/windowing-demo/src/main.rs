use std::sync::mpsc::channel;
use windowing_demo::app::{DemoApp, PRIMARY};
use windowing_demo::{control, menu};

fn main() -> eframe::Result {
    let mut args = std::env::args().skip(1);
    let mut port = None;
    let mut catalog = "default".to_string();
    let mut config =
        std::env::var_os("WINDOWING_DEMO_CONFIG").map(std::path::PathBuf::from).unwrap_or_else(|| std::env::temp_dir().join("windowing-demo"));
    while let Some(a) = args.next() {
        if a == "--control" {
            port = args.next().and_then(|p| p.parse::<u16>().ok());
        } else if a == "--catalog" {
            catalog = args.next().unwrap_or(catalog);
        } else if a == "--config-dir"
            && let Some(p) = args.next()
        {
            config = p.into();
        }
    }
    let store = match windowing_demo::config::Store::open(&config, &catalog) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("{e}");
            return Ok(());
        }
    };
    // the app's HDR output (EDR on macOS) where the display offers it
    let wgpu_options = eframe::egui_wgpu::WgpuConfiguration { hdr_output: true, ..Default::default() };
    let options = eframe::NativeOptions {
        wgpu_options,
        viewport: DemoApp::viewport(&store, DemoApp::display_key().as_ref()),
        renderer: eframe::Renderer::Wgpu,
        ..Default::default()
    };
    eframe::run_native(
        PRIMARY,
        options,
        Box::new(move |cc| {
            let ctx = cc.egui_ctx.clone();
            let control = match port {
                Some(p) => {
                    let ctx = ctx.clone();
                    Some(control::spawn(p, move || ctx.request_repaint()).map_err(std::io::Error::other)?)
                }
                None => None,
            };
            let (menu, checks) = menu::build().map_err(std::io::Error::other)?;
            let (tx, rx) = channel();
            let wake = ctx.clone();
            muda::MenuEvent::set_event_handler(Some(move |e: muda::MenuEvent| {
                let _ = tx.send(e.id.0);
                wake.request_repaint();
            }));
            if let Err(e) = <windowing_demo::platform::Backend as windowing_demo::backend::WindowBackend>::attach_menu(&menu) {
                eprintln!("menu: {e}");
            }
            let gpu = cc.wgpu_render_state.as_ref().map(|st| (windowing_demo::gpu::setup(st), st.clone()));
            Ok(Box::new(DemoApp::new(gpu, control, rx, menu, checks, catalog, store)))
        }),
    )
}
