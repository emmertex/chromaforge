//! Patch (device recovery): a window whose graphics device ran out of memory or was lost draws again.
//!
//! Upstream skips every frame it cannot draw ("the GPU device is out of memory or lost; frame skipped",
//! "Dropped frame with error: Validation"), so a window whose device is gone stays blank for good while the process
//! lives on. [`FailureWatch`] tells such a window from one frame that failed, and [`RenderState::replace_device`] gives
//! the window a new device on the same adapter: a new queue, a new egui [`Renderer`] and every egui texture uploaded
//! again from the CPU copy the renderer keeps ([`Renderer::rebuilt_on`]). `winit::Painter` then makes the window's
//! surfaces again on the new device and tells the app ([`DeviceReplaced`]), which re-registers what it had put on the
//! old device itself (native textures).

use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::{Renderer, RenderState};

/// Failed frames in a row, and for how long, that mean the window's device is gone.
pub const FAILED_FRAMES: u32 = 5;
pub const FAILED_FOR: Duration = Duration::from_millis(1500);
/// Replacements tried at most this often (a device that fails again at once is not made again every frame), and at most
/// [`MAX_REPLACEMENTS`] in [`REPLACEMENT_WINDOW`]: after that the window's device is left as it is (the app ends the run
/// itself when nothing draws, see `window_gpu::LossWatch`).
pub const REPLACE_EVERY: Duration = Duration::from_secs(10);
pub const MAX_REPLACEMENTS: usize = 3;
pub const REPLACEMENT_WINDOW: Duration = Duration::from_secs(5 * 60);

/// What the app is told when the window got a new device ([`crate::WgpuConfiguration::on_device_replaced`]).
#[derive(Clone)]
pub struct DeviceReplaced {
    /// The render state as it is now: its device, queue and renderer are the new ones (the renderer is the same
    /// shared object as before).
    pub render_state: RenderState,
    /// The egui textures that did not come back: the ones the app registered on the old device itself (native
    /// textures, [`Renderer::register_native_texture`]) and managed ones the CPU copy did not hold (over its budget).
    /// Their ids draw nothing until the app registers or uploads them again.
    pub lost_textures: Vec<epaint::TextureId>,
    /// How many devices the window has had since the app started (1 after the first replacement).
    pub generation: u64,
}

/// Watches the window's frames for a device that is out of memory or lost: [`FAILED_FRAMES`] failed frames in a row over
/// at least [`FAILED_FOR`], and not within [`REPLACE_EVERY`] of the last try. A frame that was only skipped (occluded,
/// resized) is [`FailureWatch::fine`], not a failure.
#[derive(Debug, Default)]
pub struct FailureWatch {
    streak: u32,
    since: Option<Instant>,
    tries: Vec<Instant>,
}

impl FailureWatch {
    /// A frame was drawn and shown.
    pub fn fine(&mut self) {
        self.streak = 0;
        self.since = None;
    }

    /// A frame failed at `now`.
    pub fn failed(&mut self, now: Instant) {
        self.streak = self.streak.saturating_add(1);
        self.since.get_or_insert(now);
    }

    /// Whether the device should be replaced now; `true` counts as a try.
    pub fn should_replace(&mut self, now: Instant) -> bool {
        let Some(since) = self.since else { return false };
        if self.streak < FAILED_FRAMES || now.saturating_duration_since(since) < FAILED_FOR {
            return false;
        }
        self.tries.retain(|t| now.saturating_duration_since(*t) < REPLACEMENT_WINDOW);
        if self.tries.last().is_some_and(|t| now.saturating_duration_since(*t) < REPLACE_EVERY) || self.tries.len() >= MAX_REPLACEMENTS {
            return false;
        }
        self.tries.push(now);
        // (a new device starts a new count)
        self.streak = 0;
        self.since = None;
        true
    }

    /// The failed frames in the current run.
    pub fn streak(&self) -> u32 {
        self.streak
    }
}

/// Poll a future once: wgpu's native futures are ready at once (the same as `pop_now` in `winit`); `None` where not.
pub(crate) fn ready<F: std::future::Future>(future: F) -> Option<F::Output> {
    let mut future = std::pin::pin!(future);
    let mut cx = std::task::Context::from_waker(std::task::Waker::noop());
    match future.as_mut().poll(&mut cx) {
        std::task::Poll::Ready(v) => Some(v),
        std::task::Poll::Pending => None,
    }
}

impl RenderState {
    /// Give this render state a new device and queue on its adapter and carry everything over: the shared renderer is
    /// rebuilt on the new device with every managed texture uploaded again. `Err` says why not (nothing changed then).
    /// Returns the ids of the textures that did not come back ([`DeviceReplaced::lost_textures`]).
    ///
    /// `make_device` creates the device (the app's own hook, or `Adapter::request_device`): it gets the old device's
    /// features and limits as the descriptor.
    pub fn replace_device(
        &mut self,
        make_device: &dyn Fn(&wgpu::Adapter, &wgpu::DeviceDescriptor<'static>) -> Result<(wgpu::Device, wgpu::Queue), String>,
    ) -> Result<Vec<epaint::TextureId>, String> {
        let desc = wgpu::DeviceDescriptor {
            label: Some("egui_wgpu_replacement_device"),
            required_features: self.device.features(),
            required_limits: self.device.limits(),
            ..Default::default()
        };
        let (device, queue) = make_device(&self.adapter, &desc)?;
        let lost = {
            let mut renderer = self.renderer.write();
            let (new, lost) = Renderer::rebuilt_on(&mut renderer, &device, &queue, self.target_format);
            *renderer = new;
            lost
        };
        self.device = device;
        self.queue = queue;
        Ok(lost)
    }
}

/// `Adapter::request_device` for [`RenderState::replace_device`], with an error handler that logs: the default one
/// panics on a validation error, and a device that was just made after a loss is the one most likely to see one.
pub fn request_device(adapter: &wgpu::Adapter, desc: &wgpu::DeviceDescriptor<'static>) -> Result<(wgpu::Device, wgpu::Queue), String> {
    let (device, queue) = ready(adapter.request_device(desc)).ok_or("the device was not ready at once")?.map_err(|e| e.to_string())?;
    device.on_uncaptured_error(Arc::new(|e| log::error!("egui-wgpu: graphics error on the replacement device: {e}")));
    Ok((device, queue))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_run_of_failed_frames_replaces_the_device_once_and_then_waits() {
        let mut w = FailureWatch::default();
        let t0 = Instant::now();
        for i in 0..4u32 {
            w.failed(t0 + Duration::from_millis(500 * u64::from(i)));
        }
        assert!(!w.should_replace(t0 + Duration::from_secs(2)), "four frames are not enough");
        w.failed(t0 + Duration::from_secs(2));
        assert!(w.should_replace(t0 + Duration::from_secs(2)), "five over 1.5 s");
        // the new device fails at once: not again for REPLACE_EVERY
        for i in 0..6u32 {
            w.failed(t0 + Duration::from_secs(3) + Duration::from_millis(400 * u64::from(i)));
        }
        assert!(!w.should_replace(t0 + Duration::from_secs(6)));
        assert!(w.should_replace(t0 + Duration::from_secs(13)), "10 s after the last try");
    }

    fn color_image(size: [usize; 2], c: epaint::Color32) -> epaint::ColorImage {
        epaint::ColorImage { size, source_size: epaint::Vec2::new(size[0] as f32, size[1] as f32), pixels: vec![c; size[0] * size[1]] }
    }

    /// A render state on whatever adapter the machine has (no window); `None` where there is none (CI without a GPU).
    fn state() -> Option<RenderState> {
        let config = crate::WgpuConfiguration::default();
        let instance = ready(config.wgpu_setup.new_instance())?;
        ready(RenderState::create(&config, &instance, None, crate::RendererOptions::default()))?.ok()
    }

    /// The window's device is gone: the new device carries every managed texture over (partial updates included), says
    /// which ones it could not (a texture the app registered on the old device itself), and the renderer draws on it.
    #[test]
    fn a_replaced_device_gets_every_managed_texture_back() {
        let Some(mut rs) = state() else {
            eprintln!("skipped: no graphics adapter");
            return;
        };
        let red = epaint::Color32::RED;
        let blue = epaint::Color32::BLUE;
        let (managed, partial, native) = (epaint::TextureId::Managed(7), epaint::TextureId::Managed(8), epaint::TextureId::User(0));
        {
            let mut r = rs.renderer.write();
            let opts = epaint::textures::TextureOptions::LINEAR;
            r.update_texture(&rs.device, &rs.queue, managed, &epaint::ImageDelta::full(epaint::ImageData::Color(Arc::new(color_image([4, 4], red))), opts));
            r.update_texture(&rs.device, &rs.queue, partial, &epaint::ImageDelta::full(epaint::ImageData::Color(Arc::new(color_image([4, 4], red))), opts));
            // a 2×2 patch at (1, 1)
            r.update_texture(
                &rs.device,
                &rs.queue,
                partial,
                &epaint::ImageDelta::partial([1, 1], epaint::ImageData::Color(Arc::new(color_image([2, 2], blue))), opts),
            );
            // a texture of the app's own, made on the old device
            let tex = rs.device.create_texture(&wgpu::TextureDescriptor {
                label: Some("native"),
                size: wgpu::Extent3d { width: 2, height: 2, depth_or_array_layers: 1 },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: wgpu::TextureFormat::Rgba8Unorm,
                usage: wgpu::TextureUsages::TEXTURE_BINDING,
                view_formats: &[],
            });
            let id = r.register_native_texture(&rs.device, &tex.create_view(&Default::default()), wgpu::FilterMode::Linear);
            assert_eq!(id, native);
            let (size, px) = r.mirrored_pixels(&partial).expect("mirrored");
            assert_eq!(size, [4, 4]);
            assert_eq!(px.iter().filter(|c| **c == blue).count(), 4, "the partial update is in the copy");
            assert_eq!(px.iter().filter(|c| **c == red).count(), 12);
            assert_eq!(r.mirrored_bytes(), 2 * 4 * 16);
        }
        let old_device = rs.device.clone();
        old_device.destroy();
        let lost = rs.replace_device(&request_device).expect("a new device");
        assert_eq!(lost, vec![native], "only the app's own texture is not given back");
        let scope = rs.device.push_error_scope(wgpu::ErrorFilter::Validation);
        let mut r = rs.renderer.write();
        assert!(r.texture(&managed).is_some() && r.texture(&partial).is_some(), "managed textures are on the new device");
        assert!(r.texture(&native).is_none());
        let (_, px) = r.mirrored_pixels(&partial).expect("the copy moved with them");
        assert_eq!(px.iter().filter(|c| **c == blue).count(), 4);
        // and the new renderer takes updates and frees as the old one did
        r.update_texture(
            &rs.device,
            &rs.queue,
            partial,
            &epaint::ImageDelta::partial([0, 0], epaint::ImageData::Color(Arc::new(color_image([1, 1], epaint::Color32::GREEN))), epaint::textures::TextureOptions::LINEAR),
        );
        assert_eq!(r.mirrored_pixels(&partial).map(|(_, p)| p.iter().filter(|c| **c == epaint::Color32::GREEN).count()), Some(1));
        // (a device that was the destroyed one would have raised a validation error for each of these)
        assert!(matches!(ready(scope.pop()), Some(None)), "the new device takes the uploads without an error");
        r.free_texture(&managed);
        assert!(r.mirrored_pixels(&managed).is_none());
        assert_eq!(r.mirrored_bytes(), 4 * 16);
    }

    /// A partial update of a texture this renderer does not hold (not given back after a replacement, or a user
    /// texture) used to panic in `update_texture`; it is skipped now.
    #[test]
    fn a_partial_update_of_a_texture_that_is_not_there_is_skipped() {
        let Some(rs) = state() else {
            eprintln!("skipped: no graphics adapter");
            return;
        };
        let mut r = rs.renderer.write();
        r.update_texture(
            &rs.device,
            &rs.queue,
            epaint::TextureId::Managed(99),
            &epaint::ImageDelta::partial([0, 0], epaint::ImageData::Color(Arc::new(color_image([2, 2], epaint::Color32::RED))), epaint::textures::TextureOptions::LINEAR),
        );
        assert!(r.texture(&epaint::TextureId::Managed(99)).is_none());
    }

    #[test]
    fn one_good_frame_ends_the_run() {
        let mut w = FailureWatch::default();
        let t0 = Instant::now();
        for i in 0..10u32 {
            w.failed(t0 + Duration::from_millis(400 * u64::from(i)));
        }
        w.fine();
        assert_eq!(w.streak(), 0);
        assert!(!w.should_replace(t0 + Duration::from_secs(10)));
    }

    #[test]
    fn a_device_that_keeps_failing_is_replaced_three_times_then_left() {
        let mut w = FailureWatch::default();
        let t0 = Instant::now();
        let mut replaced = 0;
        for round in 0..6u64 {
            let t = t0 + Duration::from_secs(round * 11);
            for i in 0..6u32 {
                w.failed(t + Duration::from_millis(400 * u64::from(i)));
            }
            if w.should_replace(t + Duration::from_secs(3)) {
                replaced += 1;
            }
        }
        assert_eq!(replaced, MAX_REPLACEMENTS);
    }
}
