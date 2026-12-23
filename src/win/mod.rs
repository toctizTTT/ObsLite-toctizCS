//! Windows implementation: Windows Graphics Capture, Direct3D 11, Media Foundation and WASAPI.

pub mod audio;
pub mod camera;
pub mod capture;
pub mod clip;
mod duplication;
pub mod encoder;
pub mod hotkeys;
mod mf;
mod nv12;
mod preview;
pub mod sys;
pub mod toast;
