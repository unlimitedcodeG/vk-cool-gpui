pub mod benchmark;
pub mod branding;
#[path = "core/compositor.rs"]
pub mod compositor;
#[path = "core/display_geometry.rs"]
pub mod display_geometry;
pub mod engine;
pub mod ffmpeg_video;
#[path = "core/ms9132.rs"]
pub mod ms9132;
#[path = "core/native_renderer.rs"]
pub mod native_renderer;
pub mod native_video;
#[path = "core/pawnio.rs"]
pub mod pawnio;
#[path = "core/telemetry.rs"]
pub mod telemetry;
#[path = "core/usb_display.rs"]
pub mod usb_display;

pub fn load_persisted_config() -> compositor::DisplayConfig {
    engine::load_config()
}
