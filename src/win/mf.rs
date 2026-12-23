//! Media Foundation pieces of the encoder: colour conversion on the GPU and the H.264 and AAC
//! encoders. Encoded data travels as `Packet`s, so the same packets can be written to a file
//! (see `fmp4`) or kept in memory for the replay buffer.

use std::cell::{Cell, OnceCell};
use std::mem::ManuallyDrop;
use std::sync::{Arc, Mutex, OnceLock};

use windows::Win32::Foundation::{E_FAIL, E_NOTIMPL, ERROR_MOD_NOT_FOUND, LUID, RECT};
use windows::Win32::Graphics::Direct3D11::{
    D3D11_BIND_RENDER_TARGET, D3D11_BIND_SHADER_RESOURCE, D3D11_BIND_VIDEO_ENCODER, D3D11_BOX, D3D11_VIDEO_COLOR,
    D3D11_VIDEO_COLOR_0, D3D11_VIDEO_COLOR_RGBA, ID3D11DeviceContext, D3D11_TEX2D_VPIV, D3D11_TEX2D_VPOV, D3D11_TEXTURE2D_DESC,
    D3D11_USAGE_DEFAULT, D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE, D3D11_VIDEO_PROCESSOR_COLOR_SPACE,
    D3D11_VIDEO_PROCESSOR_CONTENT_DESC, D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC, D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC_0,
    D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC, D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC_0, D3D11_VIDEO_PROCESSOR_STREAM,
    D3D11_VIDEO_USAGE_PLAYBACK_NORMAL, D3D11_VPIV_DIMENSION_TEXTURE2D, D3D11_VPOV_DIMENSION_TEXTURE2D, ID3D11Device,
    ID3D11Texture2D, ID3D11VideoContext, ID3D11VideoDevice, ID3D11VideoProcessor, ID3D11VideoProcessorEnumerator,
    ID3D11VideoProcessorInputView, ID3D11VideoProcessorOutputView,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_NV12, DXGI_RATIONAL, DXGI_SAMPLE_DESC};
use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory1, IDXGIDevice, IDXGIFactory1};
use windows::Win32::Media::MediaFoundation::{
    CODECAPI_AVEncCommonMeanBitRate, CODECAPI_AVEncCommonQuality, CODECAPI_AVEncCommonQualityVsSpeed,
    CODECAPI_AVEncCommonRateControlMode, CODECAPI_AVEncMPVDefaultBPictureCount,
    CODECAPI_AVEncMPVGOPSize,
    CODECAPI_AVEncVideoForceKeyFrame, CODECAPI_AVLowLatencyMode, ICodecAPI, IMF2DBuffer, IMFActivate,
    IMFDXGIDeviceManager, IMFMediaEventGenerator, IMFMediaType, IMFSample, IMFTransform,
    MF_E_TRANSFORM_NEED_MORE_INPUT, MF_E_TRANSFORM_STREAM_CHANGE, MF_EVENT_FLAG_NONE, MF_MT_AAC_PAYLOAD_TYPE,
    MF_MT_AUDIO_AVG_BYTES_PER_SECOND, MF_MT_AUDIO_BITS_PER_SAMPLE, MF_MT_AUDIO_BLOCK_ALIGNMENT,
    MF_MT_AUDIO_NUM_CHANNELS, MF_MT_AUDIO_SAMPLES_PER_SECOND, MF_MT_AVG_BITRATE, MF_MT_FRAME_RATE, MF_MT_FRAME_SIZE,
    MF_MT_INTERLACE_MODE, MF_MT_MAJOR_TYPE, MF_MT_MPEG_SEQUENCE_HEADER, MF_MT_MPEG2_PROFILE, MF_MT_PIXEL_ASPECT_RATIO, MF_MT_SUBTYPE, MF_MT_TRANSFER_FUNCTION,
    MF_MT_VIDEO_NOMINAL_RANGE, MF_MT_VIDEO_PRIMARIES, MF_MT_YUV_MATRIX,
    MF_TRANSFORM_ASYNC_UNLOCK, MFAudioFormat_AAC,
    MFAudioFormat_PCM, MFCreateAttributes, MFCreateDXGIDeviceManager, MFCreateDXGISurfaceBuffer, MFCreateMediaType,
    MFCreateMemoryBuffer, MFCreateSample, MFMediaType_Audio, MFMediaType_Video,
    MFNominalRange_16_235, MFSampleExtension_CleanPoint, MFT_CATEGORY_AUDIO_ENCODER, MFT_CATEGORY_VIDEO_ENCODER,
    MFT_ENUM_ADAPTER_LUID, MFT_ENUM_FLAG_HARDWARE, MFT_ENUM_FLAG_SORTANDFILTER, MFT_ENUM_FLAG_SYNCMFT,
    MFT_FRIENDLY_NAME_Attribute, MFT_MESSAGE_COMMAND_DRAIN, MFT_MESSAGE_NOTIFY_BEGIN_STREAMING,
    MFT_MESSAGE_NOTIFY_END_OF_STREAM, MFT_MESSAGE_NOTIFY_START_OF_STREAM, MFT_MESSAGE_SET_D3D_MANAGER,
    MFT_OUTPUT_DATA_BUFFER, MFT_OUTPUT_STREAM_PROVIDES_SAMPLES, MFT_REGISTER_TYPE_INFO, MF_VERSION, MFSTARTUP_FULL, MFShutdown, MFStartup, MFTEnum2,
    MFTEnumEx,
    MFVideoFormat_H264, MFVideoFormat_NV12, MFVideoInterlace_Progressive,
    MFVideoPrimaries_BT709, MFVideoTransFunc_709, MFVideoTransferMatrix_BT709,
    eAVEncCommonRateControlMode_CBR, eAVEncCommonRateControlMode_Quality, eAVEncCommonRateControlMode_UnconstrainedVBR,
    eAVEncH264VProfile_High,
};
use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::System::LibraryLoader::{LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW};
use windows::Win32::System::Variant::VARIANT;
use windows::core::{GUID, Interface, PCWSTR, Result, w};

use super::nv12::{Planes, Shaders};
use crate::capture::EncoderOptions;
use crate::config::{EncoderPreference, EncoderPreset, RateControl};
use crate::fmp4::Format;
use crate::i18n::tr;
use crate::media::{Packet, TICKS_PER_SECOND};

/// Appends a diagnostic line to `encoder.log` next to `settings.json` when `enabled` is true.
pub fn diag_log(enabled: bool, msg: &str) {
    if !enabled {
        return;
    }
    let Some(settings) = crate::config::path() else { return };
    let path = settings.with_file_name("encoder.log");
    let [y, mo, d, h, mi, s] = super::sys::local_time();
    if let Ok(mut file) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
        use std::io::Write;
        let _ = writeln!(file, "[{y:04}-{mo:02}-{d:02} {h:02}:{mi:02}:{s:02}] {msg}");
    }
}

fn matches_preference(name: &str, pref: EncoderPreference) -> bool {
    let lower = name.to_ascii_lowercase();
    match pref {
        EncoderPreference::Auto => true,
        EncoderPreference::IntelQsv => lower.contains("intel") || lower.contains("quick sync") || lower.contains("qsv"),
        EncoderPreference::Nvenc => lower.contains("nvidia") || lower.contains("nvenc"),
        EncoderPreference::AmdAmf => lower.contains("amd") || lower.contains("amf") || lower.contains("radeon") || lower.contains("vce"),
        EncoderPreference::Software => false,
    }
}

pub const AUDIO_RATE: u32 = 48_000;
const AUDIO_CHANNELS: u32 = 2;

/// Keeps Media Foundation started while it lives (start-up is reference counted), so a file
/// can still be finished after the encoder that made it is gone.
pub struct Media(());

impl Media {
    pub fn start() -> Result<Self> {
        available()?;
        // What the DLLs of some of those editions answer.
        unsafe { MFStartup(MF_VERSION, MFSTARTUP_FULL) }.map_err(|e| if e.code() == E_NOTIMPL { missing() } else { e })?;
        Ok(Self(()))
    }
}

impl Drop for Media {
    fn drop(&mut self) {
        let _ = unsafe { MFShutdown() };
    }
}

/// Whether this Windows has Media Foundation: the N and KN editions come without it. To be asked
/// before the first call to it, which would end the process there: its DLLs are loaded when first
/// used (see build.rs), so that Obs Lite starts and can say this.
fn available() -> Result<()> {
    static LOADED: OnceLock<bool> = OnceLock::new();
    if *LOADED.get_or_init(|| [w!("mfplat.dll"), w!("mf.dll"), w!("mfreadwrite.dll")].into_iter().all(load)) { Ok(()) } else { Err(missing()) }
}

/// Loads a DLL of Windows for good.
fn load(dll: PCWSTR) -> bool {
    unsafe { LoadLibraryExW(dll, None, LOAD_LIBRARY_SEARCH_SYSTEM32) }.is_ok()
}

fn missing() -> windows::core::Error {
    let text = tr!(
        "esta edición de Windows (N o KN) no trae Media Foundation: instala el Media Feature Pack en Configuración > Características opcionales y reinicia",
        "this edition of Windows (N or KN) has no Media Foundation: install the Media Feature Pack in Settings > Optional features and restart"
    );
    windows::core::Error::new(ERROR_MOD_NOT_FOUND.to_hresult(), text)
}

fn pack(high: u32, low: u32) -> u64 {
    ((high as u64) << 32) | low as u64
}

// ------------------------------------------------------------------ colour conversion

/// A GPU video processor from `input`-sized to `output`-sized pictures.
struct Processor {
    video_device: ID3D11VideoDevice,
    context: ID3D11VideoContext,
    enumerator: ID3D11VideoProcessorEnumerator,
    processor: ID3D11VideoProcessor,
}

fn full_rect((w, h): (u32, u32)) -> RECT {
    RECT { left: 0, top: 0, right: w as i32, bottom: h as i32 }
}

impl Processor {
    fn new(device: &ID3D11Device, input: (u32, u32), output: (u32, u32)) -> Result<Self> {
        unsafe {
            let video_device: ID3D11VideoDevice = device.cast()?;
            let context: ID3D11VideoContext = device.GetImmediateContext()?.cast()?;
            let rate = DXGI_RATIONAL { Numerator: 60, Denominator: 1 };
            let desc = D3D11_VIDEO_PROCESSOR_CONTENT_DESC {
                InputFrameFormat: D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
                InputFrameRate: rate,
                InputWidth: input.0,
                InputHeight: input.1,
                OutputFrameRate: rate,
                OutputWidth: output.0,
                OutputHeight: output.1,
                Usage: D3D11_VIDEO_USAGE_PLAYBACK_NORMAL,
            };
            let enumerator = video_device.CreateVideoProcessorEnumerator(&desc)?;
            let processor = video_device.CreateVideoProcessor(&enumerator, 0)?;
            context.VideoProcessorSetStreamAutoProcessingMode(&processor, 0, false);
            context.VideoProcessorSetStreamSourceRect(&processor, 0, true, Some(&full_rect(input)));
            context.VideoProcessorSetStreamDestRect(&processor, 0, true, Some(&full_rect(output)));
            context.VideoProcessorSetOutputTargetRect(&processor, true, Some(&full_rect(output)));
            Ok(Self { video_device, context, enumerator, processor })
        }
    }

    fn input_view(&self, texture: &ID3D11Texture2D) -> Result<ID3D11VideoProcessorInputView> {
        let desc = D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC {
            FourCC: 0,
            ViewDimension: D3D11_VPIV_DIMENSION_TEXTURE2D,
            Anonymous: D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC_0 { Texture2D: D3D11_TEX2D_VPIV { MipSlice: 0, ArraySlice: 0 } },
        };
        let mut view = None;
        unsafe { self.video_device.CreateVideoProcessorInputView(texture, &self.enumerator, &desc, Some(&mut view))? };
        Ok(view.expect("CreateVideoProcessorInputView returned no view"))
    }

    fn output_view(&self, texture: &ID3D11Texture2D) -> Result<ID3D11VideoProcessorOutputView> {
        let desc = D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC {
            ViewDimension: D3D11_VPOV_DIMENSION_TEXTURE2D,
            Anonymous: D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC_0 { Texture2D: D3D11_TEX2D_VPOV { MipSlice: 0 } },
        };
        let mut view = None;
        unsafe { self.video_device.CreateVideoProcessorOutputView(texture, &self.enumerator, &desc, Some(&mut view))? };
        Ok(view.expect("CreateVideoProcessorOutputView returned no view"))
    }

    fn blit(&self, input: &ID3D11VideoProcessorInputView, output: &ID3D11VideoProcessorOutputView) -> Result<()> {
        let mut stream = D3D11_VIDEO_PROCESSOR_STREAM {
            Enable: true.into(),
            OutputIndex: 0,
            InputFrameOrField: 0,
            PastFrames: 0,
            FutureFrames: 0,
            ppPastSurfaces: std::ptr::null_mut(),
            pInputSurface: ManuallyDrop::new(Some(input.clone())),
            ppFutureSurfaces: std::ptr::null_mut(),
            ppPastSurfacesRight: std::ptr::null_mut(),
            pInputSurfaceRight: ManuallyDrop::new(None),
            ppFutureSurfacesRight: std::ptr::null_mut(),
        };
        let result = unsafe { self.context.VideoProcessorBlt(&self.processor, output, 0, std::slice::from_ref(&stream)) };
        unsafe { ManuallyDrop::drop(&mut stream.pInputSurface) };
        result
    }
}

/// Converts the BGRA canvas into NV12 textures at the output size, on the GPU: with our own
/// shaders where the size stays the same (see `nv12`), else with the video processor, which also
/// scales. A texture is made the first time its slot is used: while the encoder keeps up only a
/// few are, and each is 3 MB at 1080p, 12 MB at 4K.
pub struct Converter {
    by: By,
    device: ID3D11Device,
    output: (u32, u32),
    outputs: Vec<OnceLock<(ID3D11Texture2D, Target)>>,
}

enum By {
    Shaders(Shaders),
    Processor(Processor, ID3D11VideoProcessorInputView),
}

/// Where a slot's texture is drawn into, for the way the converter draws.
enum Target {
    Planes(Planes),
    Processor(ID3D11VideoProcessorOutputView),
}

impl Converter {
    pub fn new(device: &ID3D11Device, canvas: &ID3D11Texture2D, input: (u32, u32), output: (u32, u32), count: usize) -> Result<Self> {
        let shaders = if input == output { Shaders::new(device, canvas, output) } else { None };
        // Should the first texture not take the shaders' views, the video processor does it.
        if let Some(shaders) = shaders
            && let Ok(converter) = Self::with(device, canvas, input, output, count, Some(shaders))
        {
            return Ok(converter);
        }
        Self::with(device, canvas, input, output, count, None)
    }

    /// With `shaders`, or the video processor if none.
    fn with(device: &ID3D11Device, canvas: &ID3D11Texture2D, input: (u32, u32), output: (u32, u32), count: usize, shaders: Option<Shaders>) -> Result<Self> {
        let by = match shaders {
            Some(shaders) => By::Shaders(shaders),
            None => {
                let processor = Processor::new(device, input, output)?;
                // Full-range RGB in; BT.709 limited-range YCbCr out (what players expect for HD).
                let rgb_full = D3D11_VIDEO_PROCESSOR_COLOR_SPACE { _bitfield: 0 };
                let bt709_limited = D3D11_VIDEO_PROCESSOR_COLOR_SPACE { _bitfield: (1 << 2) | (1 << 4) };
                unsafe {
                    processor.context.VideoProcessorSetStreamColorSpace(&processor.processor, 0, &rgb_full);
                    processor.context.VideoProcessorSetOutputColorSpace(&processor.processor, &bt709_limited);
                }
                let input = processor.input_view(canvas)?;
                By::Processor(processor, input)
            }
        };
        let converter = Self { by, device: device.clone(), output, outputs: (0..count).map(|_| OnceLock::new()).collect() };
        // The first one now: a card that cannot make them fails the recording as it starts.
        converter.slot(0)?;
        Ok(converter)
    }

    /// Output texture `slot` and its target, made if it was never used.
    fn slot(&self, slot: usize) -> Result<&(ID3D11Texture2D, Target)> {
        if let Some(made) = self.outputs[slot].get() {
            return Ok(made);
        }
        let texture = nv12_texture(&self.device, self.output)?;
        let target = match &self.by {
            By::Shaders(shaders) => Target::Planes(shaders.planes(&self.device, &texture)?),
            By::Processor(processor, _) => Target::Processor(processor.output_view(&texture)?),
        };
        Ok(self.outputs[slot].get_or_init(|| (texture, target)))
    }

    /// Converts the canvas into output texture `slot`.
    pub fn convert(&self, slot: usize) -> Result<()> {
        match (&self.by, &self.slot(slot)?.1) {
            (By::Shaders(shaders), Target::Planes(planes)) => {
                shaders.convert(planes);
                Ok(())
            }
            (By::Processor(processor, input), Target::Processor(view)) => processor.blit(input, view),
            _ => unreachable!("each slot's target is made for the converter's way"),
        }
    }

    /// Output texture `slot`, once something was converted into it.
    pub fn texture(&self, slot: usize) -> &ID3D11Texture2D {
        &self.outputs[slot].get().expect("a slot is converted into before its texture is used").0
    }
}

/// Draws a picture of another size onto the canvas at its placed rect, scaled to fit and
/// centred, with black around it when it is smaller: a window resized while it is recorded,
/// or stretched to fill the canvas.
pub struct Scaler {
    processor: Processor,
    /// The picture is copied here first: capture textures cannot be read by the video processor.
    copy: ID3D11Texture2D,
    input: ID3D11VideoProcessorInputView,
    output: ID3D11VideoProcessorOutputView,
    pub size: (u32, u32),
}

impl Scaler {
    pub fn new(device: &ID3D11Device, canvas: &ID3D11Texture2D, size: (u32, u32), canvas_size: (u32, u32), placed: RECT) -> Result<Self> {
        let processor = Processor::new(device, size, canvas_size)?;
        let rgb_full = D3D11_VIDEO_PROCESSOR_COLOR_SPACE { _bitfield: 0 };
        let black = D3D11_VIDEO_COLOR { Anonymous: D3D11_VIDEO_COLOR_0 { RGBA: D3D11_VIDEO_COLOR_RGBA { R: 0.0, G: 0.0, B: 0.0, A: 1.0 } } };
        unsafe {
            let (context, p) = (&processor.context, &processor.processor);
            context.VideoProcessorSetStreamColorSpace(p, 0, &rgb_full);
            context.VideoProcessorSetOutputColorSpace(p, &rgb_full);
            context.VideoProcessorSetStreamDestRect(p, 0, true, Some(&placed));
            context.VideoProcessorSetOutputBackgroundColor(p, false, &black);
        }
        let desc = D3D11_TEXTURE2D_DESC {
            Width: size.0,
            Height: size.1,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: (D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_SHADER_RESOURCE.0) as u32,
            CPUAccessFlags: 0,
            MiscFlags: 0,
        };
        let mut copy = None;
        unsafe { device.CreateTexture2D(&desc, None, Some(&mut copy))? };
        let copy = copy.expect("CreateTexture2D returned no texture");
        let input = processor.input_view(&copy)?;
        let output = processor.output_view(canvas)?;
        Ok(Self { processor, copy, input, output, size })
    }

    /// Draws `source`, a `size`-sized picture, onto the canvas.
    pub fn draw(&self, context: &ID3D11DeviceContext, source: &ID3D11Texture2D) -> Result<()> {
        let region = D3D11_BOX { left: 0, top: 0, front: 0, right: self.size.0, bottom: self.size.1, back: 1 };
        unsafe { context.CopySubresourceRegion(&self.copy, 0, 0, 0, 0, source, 0, Some(&region)) };
        self.processor.blit(&self.input, &self.output)
    }
}

fn nv12_texture(device: &ID3D11Device, (w, h): (u32, u32)) -> Result<ID3D11Texture2D> {
    let mut desc = D3D11_TEXTURE2D_DESC {
        Width: w,
        Height: h,
        MipLevels: 1,
        ArraySize: 1,
        Format: DXGI_FORMAT_NV12,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Usage: D3D11_USAGE_DEFAULT,
        BindFlags: (D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_VIDEO_ENCODER.0) as u32,
        CPUAccessFlags: 0,
        MiscFlags: 0,
    };
    let mut texture = None;
    // Older drivers do not know the video-encoder bind flag.
    if unsafe { device.CreateTexture2D(&desc, None, Some(&mut texture)) }.is_err() {
        desc.BindFlags = D3D11_BIND_RENDER_TARGET.0 as u32;
        unsafe { device.CreateTexture2D(&desc, None, Some(&mut texture))? };
    }
    Ok(texture.expect("CreateTexture2D returned no texture"))
}

// ------------------------------------------------------------------ H.264

/// What the video encoder asks for next.
#[derive(Clone, Copy)]
pub enum VideoEvent {
    NeedInput,
    HaveOutput,
    Drained,
    Other,
}

/// An H.264 encoder: a hardware one on the GPU the frames live on (asynchronous MFT) or,
/// without one, the Windows software encoder (synchronous MFT).
pub struct H264 {
    mft: IMFTransform,
    /// `None` for the software encoder, which is driven by `next` instead.
    events: Option<IMFMediaEventGenerator>,
    next: Cell<VideoEvent>,
    draining: Cell<bool>,
    codec: Option<ICodecAPI>,
    provides_samples: bool,
    size: (u32, u32),
    /// The `avcC` made from the parameter sets of the first keyframe that had them.
    avcc: OnceCell<Vec<u8>>,
    _manager: Option<IMFDXGIDeviceManager>,
    pub name: String,
    pub is_hardware: bool,
    /// Shuts the encoder down once everything above is released.
    _activated: Activated,
    /// Last: given back only once the encoder is shut down.
    _lent: Lent,
}

/// An encoder activated from its `IMFActivate`, shut down when dropped. Releasing the
/// encoder's interfaces is not enough: until `ShutdownObject`, a hardware encoder keeps the D3D
/// device it was given alive, with every texture made on it (each 1080p recording left about
/// 120 MB behind).
struct Activated(IMFActivate);

impl Drop for Activated {
    fn drop(&mut self) {
        let _ = unsafe { self.0.ShutdownObject() };
    }
}

impl H264 {
    pub fn new(device: &ID3D11Device, size: (u32, u32), fps: u32, bitrate: u32, opts: EncoderOptions) -> std::result::Result<Self, String> {
        let mut lent = if opts.preference == EncoderPreference::Software {
            Lent(None)
        } else {
            Lent(unsafe { hardware_encoders(device) }.ok())
        };
        let hardware = lent.0.as_ref().map(|listed| listed.encoders.clone()).unwrap_or_default();
        let software = unsafe { software_encoders() }.map_err(|e| e.to_string())?;
        // Prioritize preferred hardware vendor when selected, falling back to other hardware then software.
        let mut preferred_hw = Vec::new();
        let mut other_hw = Vec::new();
        for a in hardware {
            let name = string_attribute(&a, &MFT_FRIENDLY_NAME_Attribute).unwrap_or_default();
            if opts.preference != EncoderPreference::Auto && matches_preference(&name, opts.preference) {
                preferred_hw.push((a, true));
            } else {
                other_hw.push((a, true));
            }
        }
        if !matches!(opts.preference, EncoderPreference::Auto | EncoderPreference::Software) && preferred_hw.is_empty() {
            diag_log(opts.log_enabled, &format!("Preferred encoder {:?} not found; falling back to auto", opts.preference));
        }
        let mut last_error = "no H.264 encoder".to_owned();
        let candidates = preferred_hw.into_iter().chain(other_hw).chain(software.into_iter().map(|a| (a, false)));
        for (activate, is_hw) in candidates {
            let cand_name = string_attribute(&activate, &MFT_FRIENDLY_NAME_Attribute).unwrap_or_else(|| "H.264 (software)".to_owned());
            match unsafe { Self::open(device, &activate, is_hw, size, fps, bitrate, opts) } {
                Ok(encoder) => {
                    diag_log(
                        opts.log_enabled,
                        &format!(
                            "Opened encoder '{}' (hw={is_hw}, {}x{}@{}fps, {} kbps, rc={:?}, gop={}s, preset={:?})",
                            encoder.name, size.0, size.1, fps, bitrate / 1000, opts.rate_control, opts.keyframe_interval_secs, opts.preset
                        ),
                    );
                    return Ok(Self { _lent: lent, ..encoder });
                }
                Err(e) => {
                    diag_log(opts.log_enabled, &format!("Failed encoder '{cand_name}' (hw={is_hw}): {e}"));
                    // The list may be out of date (a new graphics driver): not given back, so the
                    // next recording lists them again.
                    if is_hw {
                        lent.0 = None;
                    }
                    last_error = e.to_string();
                }
            }
        }
        Err(last_error)
    }

    unsafe fn open(
        device: &ID3D11Device,
        activate: &IMFActivate,
        hardware: bool,
        size: (u32, u32),
        fps: u32,
        bitrate: u32,
        opts: EncoderOptions,
    ) -> Result<Self> {
        unsafe {
            let name = string_attribute(activate, &MFT_FRIENDLY_NAME_Attribute).unwrap_or_else(|| "H.264 (software)".to_owned());
            let mft: IMFTransform = activate.ActivateObject()?;
            // Shuts it down also if setting it up fails below.
            let activated = Activated(activate.clone());
            let manager = if hardware {
                mft.GetAttributes()?.SetUINT32(&MF_TRANSFORM_ASYNC_UNLOCK, 1)?;
                let mut token = 0;
                let mut manager = None;
                MFCreateDXGIDeviceManager(&mut token, &mut manager)?;
                let manager = manager.expect("MFCreateDXGIDeviceManager returned no manager");
                manager.ResetDevice(device, token)?;
                mft.ProcessMessage(MFT_MESSAGE_SET_D3D_MANAGER, manager.as_raw() as usize)?;
                Some(manager)
            } else {
                None
            };

            // Not every encoder supports every setting; what it rejects keeps its default.
            let codec = mft.cast::<ICodecAPI>().ok();
            if let Some(codec) = &codec {
                let set = |key: &GUID, label: &str, value: u32| {
                    if let Err(e) = codec.SetValue(key, &VARIANT::from(value)) {
                        diag_log(opts.log_enabled, &format!("'{name}' rejected {label}={value}: {e}"));
                    }
                };
                let rc_mode = match opts.rate_control {
                    RateControl::Vbr => eAVEncCommonRateControlMode_UnconstrainedVBR.0 as u32,
                    RateControl::Cbr => eAVEncCommonRateControlMode_CBR.0 as u32,
                    RateControl::Cqp => eAVEncCommonRateControlMode_Quality.0 as u32,
                };
                set(&CODECAPI_AVEncCommonRateControlMode, "RateControlMode", rc_mode);
                if opts.rate_control == RateControl::Cqp {
                    set(&CODECAPI_AVEncCommonQuality, "Quality", 75);
                } else {
                    set(&CODECAPI_AVEncCommonMeanBitRate, "MeanBitRate", bitrate);
                }
                let gop_secs = opts.keyframe_interval_secs.clamp(1, 10);
                set(&CODECAPI_AVEncMPVGOPSize, "GOPSize", fps * gop_secs);
                // Low latency encodes one frame at a time: Quick Sync on Intel UHD graphics then
                // takes only about 68 frames a second, so above 60 it is left off.
                let (low_latency, quality_vs_speed) = match opts.preset {
                    EncoderPreset::LowLatency => (fps <= 60, None),
                    EncoderPreset::Balanced => (false, Some(50u32)),
                    EncoderPreset::Quality => (false, Some(100u32)),
                };
                // Low Latency (the default) leaves both exactly as before the Advanced tab existed.
                if low_latency || opts.preset != EncoderPreset::LowLatency {
                    if let Err(e) = codec.SetValue(&CODECAPI_AVLowLatencyMode, &VARIANT::from(low_latency)) {
                        diag_log(opts.log_enabled, &format!("'{name}' rejected LowLatencyMode={low_latency}: {e}"));
                    }
                }
                if let Some(q) = quality_vs_speed {
                    set(&CODECAPI_AVEncCommonQualityVsSpeed, "QualityVsSpeed", q);
                }
                // Frames come out in the order they are shown: the MP4 writer gives them no
                // separate decoding times. Low latency already means this for most encoders, and
                // without it this keeps them in order (checked at 120 fps on Quick Sync).
                set(&CODECAPI_AVEncMPVDefaultBPictureCount, "DefaultBPictureCount", 0);
            }

            let output = MFCreateMediaType()?;
            output.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
            output.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_H264)?;
            output.SetUINT32(&MF_MT_AVG_BITRATE, bitrate)?;
            output.SetUINT64(&MF_MT_FRAME_SIZE, pack(size.0, size.1))?;
            output.SetUINT64(&MF_MT_FRAME_RATE, pack(fps, 1))?;
            output.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, pack(1, 1))?;
            output.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
            output.SetUINT32(&MF_MT_MPEG2_PROFILE, eAVEncH264VProfile_High.0 as u32)?;
            // Signalled in the stream, so players do not have to guess the colours (where an
            // encoder leaves it out, `bt709_sps` puts it in).
            output.SetUINT32(&MF_MT_YUV_MATRIX, MFVideoTransferMatrix_BT709.0 as u32)?;
            output.SetUINT32(&MF_MT_VIDEO_PRIMARIES, MFVideoPrimaries_BT709.0 as u32)?;
            output.SetUINT32(&MF_MT_TRANSFER_FUNCTION, MFVideoTransFunc_709.0 as u32)?;
            output.SetUINT32(&MF_MT_VIDEO_NOMINAL_RANGE, MFNominalRange_16_235.0 as u32)?;
            mft.SetOutputType(0, &output, 0)?;

            let mut input = None;
            for i in 0.. {
                let Ok(candidate) = mft.GetInputAvailableType(0, i) else { break };
                if candidate.GetGUID(&MF_MT_SUBTYPE)? == MFVideoFormat_NV12 {
                    input = Some(candidate);
                    break;
                }
            }
            let input = input.ok_or_else(|| windows::core::Error::from(E_NOTIMPL))?;
            input.SetUINT64(&MF_MT_FRAME_SIZE, pack(size.0, size.1))?;
            input.SetUINT64(&MF_MT_FRAME_RATE, pack(fps, 1))?;
            input.SetUINT32(&MF_MT_YUV_MATRIX, MFVideoTransferMatrix_BT709.0 as u32)?;
            input.SetUINT32(&MF_MT_VIDEO_NOMINAL_RANGE, MFNominalRange_16_235.0 as u32)?;
            mft.SetInputType(0, &input, 0)?;

            let provides_samples = mft.GetOutputStreamInfo(0)?.dwFlags & MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 as u32 != 0;
            mft.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)?;
            mft.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)?;
            Ok(Self {
                events: if hardware { Some(mft.cast()?) } else { None },
                next: Cell::new(VideoEvent::NeedInput),
                draining: Cell::new(false),
                codec,
                mft,
                provides_samples,
                size,
                avcc: OnceCell::new(),
                _manager: manager,
                name,
                is_hardware: hardware,
                _activated: activated,
                _lent: Lent(None),
            })
        }
    }

    /// Blocks until the encoder asks for something. An encoder that fails (a GPU reset, a driver
    /// error) says so with `MEError` or a failed status, and may send nothing after it: that is
    /// an error, not an event to wait past.
    pub fn next_event(&self) -> Result<VideoEvent> {
        use windows::Win32::Media::MediaFoundation::{
            MEError, METransformDrainComplete, METransformHaveOutput, METransformNeedInput,
        };
        let Some(events) = &self.events else { return Ok(self.next.get()) };
        let event = unsafe { events.GetEvent(MF_EVENT_FLAG_NONE)? };
        unsafe { event.GetStatus()? }.ok()?;
        Ok(match unsafe { event.GetType()? } {
            t if t == MEError.0 as u32 => return Err(E_FAIL.into()),
            t if t == METransformNeedInput.0 as u32 => VideoEvent::NeedInput,
            t if t == METransformHaveOutput.0 as u32 => VideoEvent::HaveOutput,
            t if t == METransformDrainComplete.0 as u32 => VideoEvent::Drained,
            _ => VideoEvent::Other,
        })
    }

    /// Hands an NV12 frame to the encoder (only after a `NeedInput` event).
    pub fn push(&self, texture: &ID3D11Texture2D, time: i64, duration: i64) -> Result<()> {
        unsafe {
            let buffer = MFCreateDXGISurfaceBuffer(&ID3D11Texture2D::IID, texture, 0, false)?;
            buffer.SetCurrentLength(buffer.cast::<IMF2DBuffer>()?.GetContiguousLength()?)?;
            let sample = MFCreateSample()?;
            sample.AddBuffer(&buffer)?;
            sample.SetSampleTime(time)?;
            sample.SetSampleDuration(duration)?;
            self.mft.ProcessInput(0, &sample, 0)?;
        }
        self.next.set(VideoEvent::HaveOutput);
        Ok(())
    }

    /// The encoded frame (only after a `HaveOutput` event); `None` if there is none yet. Its
    /// NAL units come each after its length, as MP4 keeps them.
    pub fn pull(&self) -> Result<Option<Packet>> {
        let repack = |stream: &[u8]| {
            with_bt709(&nal_units(stream), |units| {
                if self.avcc.get().is_none()
                    && let Some(avcc) = avc_config(units)
                {
                    let _ = self.avcc.set(avcc);
                }
                length_prefixed(stream, units)
            })
        };
        match unsafe { pull(&self.mft, self.provides_samples, repack)? } {
            Pulled::Packet(packet) => Ok(Some(packet)),
            Pulled::FormatChanged => Ok(None),
            Pulled::NeedInput => {
                self.next.set(if self.draining.get() { VideoEvent::Drained } else { VideoEvent::NeedInput });
                Ok(None)
            }
        }
    }

    /// Makes the next frame a keyframe, so a recording can start right away.
    pub fn force_keyframe(&self) {
        if let Some(codec) = &self.codec {
            let _ = unsafe { codec.SetValue(&CODECAPI_AVEncVideoForceKeyFrame, &VARIANT::from(1u32)) };
        }
    }

    /// Asks for the remaining frames; a `Drained` event follows them.
    pub fn drain(&self) -> Result<()> {
        unsafe {
            self.mft.ProcessMessage(MFT_MESSAGE_NOTIFY_END_OF_STREAM, 0)?;
            self.mft.ProcessMessage(MFT_MESSAGE_COMMAND_DRAIN, 0)?;
        }
        self.draining.set(true);
        self.next.set(VideoEvent::HaveOutput);
        Ok(())
    }

    /// The stream description for the MP4 writer, once a keyframe has been pulled. Its
    /// parameter sets come from the stream itself, or else from the encoder's output type.
    pub fn format(&self) -> std::result::Result<Format, String> {
        let avcc = match self.avcc.get() {
            Some(avcc) => avcc.clone(),
            None => unsafe { self.mft.GetOutputCurrentType(0) }
                .and_then(|t| unsafe { blob(&t, &MF_MT_MPEG_SEQUENCE_HEADER) })
                .ok()
                .and_then(|header| with_bt709(&nal_units(&header), avc_config))
                .ok_or("the H.264 encoder gave no SPS and PPS")?,
        };
        Ok(Format::Video { width: self.size.0, height: self.size.1, avcc })
    }
}

/// A byte array attribute.
unsafe fn blob(attributes: &IMFMediaType, key: &GUID) -> Result<Vec<u8>> {
    unsafe {
        let mut data = vec![0; attributes.GetBlobSize(key)? as usize];
        let mut len = 0;
        attributes.GetBlob(key, &mut data, Some(&mut len))?;
        data.truncate(len as usize);
        Ok(data)
    }
}

/// The NAL units of an H.264 stream with start codes (what Media Foundation's encoders give),
/// without the zeros that may follow them; none if `stream` does not start with a start code.
fn nal_units(stream: &[u8]) -> Vec<&[u8]> {
    let mut units = Vec::new();
    if !(stream.starts_with(&[0, 0, 1]) || stream.starts_with(&[0, 0, 0, 1])) {
        return units;
    }
    let end = |unit: &[u8]| unit.len() - unit.iter().rev().take_while(|&&b| b == 0).count();
    let (mut begin, mut i) = (None, 0);
    while i + 3 <= stream.len() {
        if stream[i + 2] > 1 {
            // No start code begins at i, i + 1 or i + 2.
            i += 3;
        } else if stream[i..i + 3] == [0, 0, 1] {
            if let Some(b) = begin {
                units.push(&stream[b..b + end(&stream[b..i])]);
            }
            i += 3;
            begin = Some(i);
        } else {
            i += 1;
        }
    }
    if let Some(b) = begin {
        units.push(&stream[b..b + end(&stream[b..])]);
    }
    units.retain(|u| !u.is_empty());
    units
}

/// `units` of `stream` each after its length in 4 bytes, the way MP4 keeps H.264; `stream` as
/// it is if it had no start codes. Made in place of the plain copy out of the encoder's buffer.
fn length_prefixed(stream: &[u8], units: &[&[u8]]) -> Arc<[u8]> {
    if units.is_empty() {
        return stream.into();
    }
    let mut packet = Arc::<[u8]>::new_uninit_slice(units.iter().map(|u| 4 + u.len()).sum());
    let out = Arc::get_mut(&mut packet).expect("just made");
    let mut at = 0;
    for unit in units {
        out[at..at + 4].write_copy_of_slice(&(unit.len() as u32).to_be_bytes());
        out[at + 4..at + 4 + unit.len()].write_copy_of_slice(unit);
        at += 4 + unit.len();
    }
    debug_assert_eq!(at, out.len());
    // SAFETY: the lengths and units above fill every byte.
    unsafe { packet.assume_init() }
}

/// The AVC decoder configuration record (`avcC`) for the SPS and PPS among `units`.
fn avc_config(units: &[&[u8]]) -> Option<Vec<u8>> {
    let of_type = |kind: u8| units.iter().filter(move |u| u[0] & 0x1F == kind);
    let (sps, pps): (Vec<&[u8]>, Vec<&[u8]>) = (of_type(7).copied().collect(), of_type(8).copied().collect());
    let first = sps.first().filter(|s| s.len() >= 4)?;
    if pps.is_empty() {
        return None;
    }
    // Version 1, profile, its compatibility flags and level, 4-byte lengths.
    let mut avcc = vec![1, first[1], first[2], first[3], 0xFF, 0xE0 | sps.len() as u8];
    for s in &sps {
        avcc.extend((s.len() as u16).to_be_bytes());
        avcc.extend_from_slice(s);
    }
    avcc.push(pps.len() as u8);
    for p in &pps {
        avcc.extend((p.len() as u16).to_be_bytes());
        avcc.extend_from_slice(p);
    }
    // Profiles above Main also give the chroma format and bit depths: 4:2:0 and 8 bits, as
    // NV12 goes in.
    if !matches!(first[1], 66 | 77 | 88) {
        avcc.extend([0xFC | 1, 0xF8, 0xF8, 0]);
    }
    Some(avcc)
}

/// `f` of `units` with every SPS among them saying BT.709 (see `bt709_sps`). Only a keyframe
/// has one, so other frames are passed on as they are.
fn with_bt709<R>(units: &[&[u8]], f: impl FnOnce(&[&[u8]]) -> R) -> R {
    let tagged: Vec<(usize, Vec<u8>)> =
        units.iter().enumerate().filter(|(_, u)| u[0] & 0x1F == 7).filter_map(|(i, u)| Some((i, bt709_sps(u)?))).collect();
    if tagged.is_empty() {
        return f(units);
    }
    let mut units: Vec<&[u8]> = units.to_vec();
    for (i, sps) in &tagged {
        units[*i] = sps;
    }
    f(&units)
}

/// `sps` (an SPS NAL unit) also saying that its colours are BT.709 (primaries, transfer and
/// matrix), or `None` if it says so already or cannot be read. The output type asks the encoder
/// for this, but Quick Sync leaves it out of the stream: the MP4's `colr` box still says it,
/// but a player that reads only the stream guesses, and one that guesses the formula of SD
/// video shows pure red about a tenth darker than on screen.
fn bt709_sps(sps: &[u8]) -> Option<Vec<u8>> {
    // The payload without the bytes that keep start codes out of it.
    let (mut rbsp, mut zeros) = (Vec::with_capacity(sps.len()), 0);
    for &b in sps.get(1..)? {
        if zeros >= 2 && b == 3 {
            zeros = 0;
            continue;
        }
        zeros = if b == 0 { zeros + 1 } else { 0 };
        rbsp.push(b);
    }
    let mut r = Bits { data: &rbsp, at: 0 };
    let profile = r.bits(8)?;
    r.bits(16)?; // constraint flags and level
    r.ue()?; // seq_parameter_set_id
    if matches!(profile, 100 | 110 | 122 | 244 | 44 | 83 | 86 | 118 | 128 | 138 | 139 | 134 | 135) {
        let chroma = r.ue()?;
        if chroma == 3 {
            r.bit()?;
        }
        r.ue()?; // bit depths
        r.ue()?;
        r.bit()?;
        if r.bit()? == 1 {
            for list in 0..if chroma == 3 { 12 } else { 8 } {
                if r.bit()? == 1 {
                    let (mut last, mut next) = (8, 8);
                    for _ in 0..if list < 6 { 16 } else { 64 } {
                        if next != 0 {
                            next = (last + r.se()? + 256) % 256;
                        }
                        if next != 0 {
                            last = next;
                        }
                    }
                }
            }
        }
    }
    r.ue()?; // log2_max_frame_num
    match r.ue()? {
        0 => drop(r.ue()?),
        1 => {
            r.bit()?;
            r.se()?;
            r.se()?;
            for _ in 0..r.ue()? {
                r.se()?;
            }
        }
        _ => {}
    }
    r.ue()?; // max_num_ref_frames
    r.bit()?;
    r.ue()?; // size in macroblocks
    r.ue()?;
    if r.bit()? == 0 {
        r.bit()?;
    }
    r.bit()?;
    if r.bit()? == 1 {
        for _ in 0..4 {
            r.ue()?; // cropping
        }
    }
    // video_format 5 (unspecified), limited range, then the colour description: BT.709's
    // primaries, transfer and matrix (1 each).
    const SIGNAL: [(u32, u32); 4] = [(5, 3), (0, 1), (1, 1), (0x01_01_01, 24)];
    // The bit at `skip` is replaced by `insert`.
    let (at, mut insert) = (r.at, Vec::new());
    let skip = if r.bit()? == 0 {
        // No VUI: one with only the signal type, all else absent.
        insert.extend([(1, 1), (0, 1), (0, 1), (1, 1)]);
        insert.extend(SIGNAL);
        insert.extend([(0, 1); 6]); // chroma location, timing, two HRDs, picture structure, bitstream restriction
        at
    } else {
        if r.bit()? == 1 && r.bits(8)? == 255 {
            r.bits(32)?; // sample aspect ratio
        }
        if r.bit()? == 1 {
            r.bit()?; // overscan
        }
        let signal = r.at;
        if r.bit()? == 0 {
            insert.push((1, 1));
            insert.extend(SIGNAL);
            signal
        } else {
            r.bits(4)?; // video_format and full range, kept
            let described = r.at;
            if r.bit()? == 1 {
                return None;
            }
            insert.extend([(1, 1), SIGNAL[3]]);
            described
        }
    };
    // The rest is copied up to the stop bit, which is written again after it.
    let last = rbsp.iter().rposition(|&b| b != 0)?;
    let stop = last * 8 + 7 - rbsp[last].trailing_zeros() as usize;
    if stop <= skip {
        return None;
    }
    let mut out = Writer::default();
    let copy = |out: &mut Writer, from: usize, to: usize| (from..to).for_each(|i| out.put(u32::from(rbsp[i / 8] >> (7 - i % 8) & 1), 1));
    copy(&mut out, 0, skip);
    insert.iter().for_each(|&(value, n)| out.put(value, n));
    copy(&mut out, skip + 1, stop);
    out.put(1, 1);
    while !out.bits.is_multiple_of(8) {
        out.put(0, 1);
    }
    // Header byte, then the payload with start codes kept out of it again.
    let (mut nal, mut zeros) = (vec![sps[0]], 0);
    for &b in &out.bytes {
        if zeros >= 2 && b <= 3 {
            nal.push(3);
            zeros = 0;
        }
        zeros = if b == 0 { zeros + 1 } else { 0 };
        nal.push(b);
    }
    Some(nal)
}

/// Reads an H.264 payload bit by bit.
struct Bits<'a> {
    data: &'a [u8],
    at: usize,
}

impl Bits<'_> {
    fn bit(&mut self) -> Option<u32> {
        let bit = self.data.get(self.at / 8)? >> (7 - self.at % 8) & 1;
        self.at += 1;
        Some(u32::from(bit))
    }

    fn bits(&mut self, n: u32) -> Option<u32> {
        (0..n).try_fold(0, |value, _| Some(value << 1 | self.bit()?))
    }

    /// An unsigned Exp-Golomb number.
    fn ue(&mut self) -> Option<u32> {
        let mut zeros = 0;
        while self.bit()? == 0 {
            zeros += 1;
            if zeros > 31 {
                return None;
            }
        }
        Some((1u32 << zeros) - 1 + self.bits(zeros)?)
    }

    /// A signed Exp-Golomb number.
    fn se(&mut self) -> Option<i64> {
        let k = i64::from(self.ue()?);
        Some(if k & 1 == 1 { (k + 1) / 2 } else { -(k / 2) })
    }
}

/// Writes bits, the first one highest.
#[derive(Default)]
struct Writer {
    bytes: Vec<u8>,
    bits: usize,
}

impl Writer {
    fn put(&mut self, value: u32, n: u32) {
        for i in (0..n).rev() {
            if self.bits.is_multiple_of(8) {
                self.bytes.push(0);
            }
            *self.bytes.last_mut().expect("just pushed") |= ((value >> i & 1) as u8) << (7 - self.bits % 8);
            self.bits += 1;
        }
    }
}

/// The hardware H.264 encoders of one GPU (its adapter), with Media Foundation kept started for
/// them. Listing them took half a second at the start of every recording, and over a second the
/// first time (the GPU's encoder libraries load), while the screen was not being recorded: they
/// are listed once, before the first recording (see `list_hardware_encoders_early`).
struct Listed {
    adapter: LUID,
    encoders: Vec<IMFActivate>,
    _media: Media,
}

// Media Foundation's activation objects are free-threaded.
unsafe impl Send for Listed {}

/// Empty while a recording has the list: until it is shut down, an encoder's activation object
/// gives that same encoder again. One left over from a session still ending (the replay buffer just
/// turned off), or hung, would be shared by the next one, and shut down under it.
static LISTED: Mutex<Option<Listed>> = Mutex::new(None);

/// The list, lent to a recording for its encoder; given back when dropped.
struct Lent(Option<Listed>);

impl Drop for Lent {
    fn drop(&mut self) {
        if let Some(listed) = self.0.take() {
            // The one it replaces, of a session that overlapped, goes once the lock is released.
            let _replaced = LISTED.lock().unwrap().replace(listed);
        }
    }
}

/// Takes the list of the GPU the device (and so every frame) lives on, or lists it.
unsafe fn hardware_encoders(device: &ID3D11Device) -> Result<Listed> {
    let adapter = unsafe { device.cast::<IDXGIDevice>()?.GetAdapter()?.GetDesc()? }.AdapterLuid;
    // Waits for a list being made, and is waited for while it makes one.
    let mut listed = LISTED.lock().unwrap();
    match listed.take_if(|l| l.adapter == adapter) {
        Some(listed) => Ok(listed),
        None => list_hardware_encoders(adapter),
    }
}

fn list_hardware_encoders(adapter: LUID) -> Result<Listed> {
    let media = Media::start()?;
    let encoders = unsafe {
        let mut attributes = None;
        MFCreateAttributes(&mut attributes, 1)?;
        let attributes = attributes.expect("MFCreateAttributes returned nothing");
        let luid = std::slice::from_raw_parts((&raw const adapter).cast::<u8>(), size_of_val(&adapter));
        attributes.SetBlob(&MFT_ENUM_ADAPTER_LUID, luid)?;
        let input = MFT_REGISTER_TYPE_INFO { guidMajorType: MFMediaType_Video, guidSubtype: MFVideoFormat_NV12 };
        let output = MFT_REGISTER_TYPE_INFO { guidMajorType: MFMediaType_Video, guidSubtype: MFVideoFormat_H264 };
        let mut array = std::ptr::null_mut();
        let mut count = 0;
        let flags = MFT_ENUM_FLAG_HARDWARE | MFT_ENUM_FLAG_SORTANDFILTER;
        MFTEnum2(MFT_CATEGORY_VIDEO_ENCODER, flags, Some(&input), Some(&output), &attributes, &mut array, &mut count)?;
        take_activates(array, count)
    };
    Ok(Listed { adapter, encoders, _media: media })
}

/// Lists the hardware encoders of Windows' default graphics card, the one the screen is on unless
/// a laptop has two, in the background, so that the first recording starts at once.
pub fn list_hardware_encoders_early() {
    let _ = std::thread::Builder::new().name("list-encoders".into()).spawn(|| unsafe {
        // The list outlives this thread.
        super::sys::init_com();
        let Ok(factory) = CreateDXGIFactory1::<IDXGIFactory1>() else { return };
        let Ok(desc) = factory.EnumAdapters1(0).and_then(|a| a.GetDesc1()) else { return };
        // Held while listing: a recording that starts meanwhile waits for this list.
        let mut listed = LISTED.lock().unwrap();
        if listed.is_none() {
            *listed = list_hardware_encoders(desc.AdapterLuid).ok();
        }
    });
}

unsafe fn software_encoders() -> Result<Vec<IMFActivate>> {
    unsafe {
        let input = MFT_REGISTER_TYPE_INFO { guidMajorType: MFMediaType_Video, guidSubtype: MFVideoFormat_NV12 };
        let output = MFT_REGISTER_TYPE_INFO { guidMajorType: MFMediaType_Video, guidSubtype: MFVideoFormat_H264 };
        let mut array = std::ptr::null_mut();
        let mut count = 0;
        let flags = MFT_ENUM_FLAG_SYNCMFT | MFT_ENUM_FLAG_SORTANDFILTER;
        MFTEnumEx(MFT_CATEGORY_VIDEO_ENCODER, flags, Some(&input), Some(&output), &mut array, &mut count)?;
        Ok(take_activates(array, count))
    }
}

unsafe fn take_activates(array: *mut Option<IMFActivate>, count: u32) -> Vec<IMFActivate> {
    if array.is_null() {
        return Vec::new();
    }
    let list = unsafe { std::slice::from_raw_parts_mut(array, count as usize) }.iter_mut().filter_map(Option::take).collect();
    unsafe { CoTaskMemFree(Some(array as *const _)) };
    list
}

fn string_attribute(activate: &IMFActivate, key: &GUID) -> Option<String> {
    unsafe {
        let mut value = windows::core::PWSTR::null();
        let mut len = 0;
        activate.GetAllocatedString(key, &mut value, &mut len).ok()?;
        let text = value.to_string().ok();
        CoTaskMemFree(Some(value.0 as *const _));
        text
    }
}

enum Pulled {
    Packet(Packet),
    NeedInput,
    FormatChanged,
}

/// One `ProcessOutput` call; `copy` makes the packet's data out of the encoder's.
unsafe fn pull(mft: &IMFTransform, provides_samples: bool, copy: impl FnOnce(&[u8]) -> Arc<[u8]>) -> Result<Pulled> {
    unsafe {
        let sample = if provides_samples {
            None
        } else {
            let size = mft.GetOutputStreamInfo(0)?.cbSize.max(1);
            let sample = MFCreateSample()?;
            sample.AddBuffer(&MFCreateMemoryBuffer(size)?)?;
            Some(sample)
        };
        let mut output = [MFT_OUTPUT_DATA_BUFFER {
            dwStreamID: 0,
            pSample: ManuallyDrop::new(sample),
            dwStatus: 0,
            pEvents: ManuallyDrop::new(None),
        }];
        let mut status = 0;
        let result = mft.ProcessOutput(0, &mut output, &mut status);
        let sample = ManuallyDrop::take(&mut output[0].pSample);
        drop(ManuallyDrop::take(&mut output[0].pEvents));
        match result {
            Ok(()) => match sample {
                Some(sample) => Ok(Pulled::Packet(to_packet(&sample, copy)?)),
                None => Ok(Pulled::NeedInput),
            },
            Err(e) if e.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => Ok(Pulled::NeedInput),
            Err(e) if e.code() == MF_E_TRANSFORM_STREAM_CHANGE => {
                let format = mft.GetOutputAvailableType(0, 0)?;
                mft.SetOutputType(0, &format, 0)?;
                Ok(Pulled::FormatChanged)
            }
            Err(e) => Err(e),
        }
    }
}

fn to_packet(sample: &IMFSample, copy: impl FnOnce(&[u8]) -> Arc<[u8]>) -> Result<Packet> {
    unsafe {
        let buffer = sample.ConvertToContiguousBuffer()?;
        let mut data = std::ptr::null_mut();
        let mut len = 0;
        buffer.Lock(&mut data, None, Some(&mut len))?;
        let bytes = copy(std::slice::from_raw_parts(data, len as usize));
        buffer.Unlock()?;
        Ok(Packet {
            data: bytes,
            time: sample.GetSampleTime()?,
            duration: sample.GetSampleDuration().unwrap_or(0),
            key: sample.GetUINT32(&MFSampleExtension_CleanPoint).unwrap_or(0) != 0,
            track: 0,
        })
    }
}

// ------------------------------------------------------------------ AAC

#[cfg(test)]
pub const AAC_BITRATE: u32 = 192_000;

/// The Windows AAC encoder: 48 kHz stereo 16-bit PCM in, AAC-LC out.
pub struct Aac {
    mft: IMFTransform,
    frames: u64,
    pub bitrate: u32,
    _activated: Activated,
}

impl Aac {
    pub fn new(requested_bitrate: u32, log_enabled: bool) -> Result<Self> {
        unsafe {
            let input = MFT_REGISTER_TYPE_INFO { guidMajorType: MFMediaType_Audio, guidSubtype: MFAudioFormat_PCM };
            let output = MFT_REGISTER_TYPE_INFO { guidMajorType: MFMediaType_Audio, guidSubtype: MFAudioFormat_AAC };
            let mut array = std::ptr::null_mut();
            let mut count = 0;
            let flags = MFT_ENUM_FLAG_SYNCMFT | MFT_ENUM_FLAG_SORTANDFILTER;
            MFTEnumEx(MFT_CATEGORY_AUDIO_ENCODER, flags, Some(&input), Some(&output), &mut array, &mut count)?;
            let activate = take_activates(array, count).into_iter().next();
            let activate = activate.ok_or_else(|| windows::core::Error::from(E_NOTIMPL))?;
            let mft: IMFTransform = activate.ActivateObject()?;
            let activated = Activated(activate);

            let audio = |subtype: &GUID| -> Result<IMFMediaType> {
                let t = MFCreateMediaType()?;
                t.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio)?;
                t.SetGUID(&MF_MT_SUBTYPE, subtype)?;
                t.SetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE, 16)?;
                t.SetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND, AUDIO_RATE)?;
                t.SetUINT32(&MF_MT_AUDIO_NUM_CHANNELS, AUDIO_CHANNELS)?;
                Ok(t)
            };
            // Microsoft's built-in AAC encoder accepts up to 192 kbps on most Windows builds;
            // fall back cleanly if a higher requested bitrate is rejected.
            let mut candidates = vec![requested_bitrate];
            for fb in [192_000, 160_000, 128_000] {
                if !candidates.contains(&fb) && fb < requested_bitrate {
                    candidates.push(fb);
                }
            }
            let mut chosen = None;
            let mut last_err = None;
            for bps in candidates {
                let aac = audio(&MFAudioFormat_AAC)?;
                aac.SetUINT32(&MF_MT_AUDIO_AVG_BYTES_PER_SECOND, bps / 8)?;
                aac.SetUINT32(&MF_MT_AAC_PAYLOAD_TYPE, 0)?;
                match mft.SetOutputType(0, &aac, 0) {
                    Ok(()) => {
                        if bps != requested_bitrate {
                            diag_log(
                                log_enabled,
                                &format!("AAC encoder rejected {} kbps; fell back to {} kbps", requested_bitrate / 1000, bps / 1000),
                            );
                        } else {
                            diag_log(log_enabled, &format!("AAC encoder configured at {} kbps", bps / 1000));
                        }
                        chosen = Some(bps);
                        break;
                    }
                    Err(e) => last_err = Some(e),
                }
            }
            let bitrate = chosen.ok_or_else(|| last_err.unwrap_or_else(|| windows::core::Error::from(windows::Win32::Foundation::E_FAIL)))?;
            let pcm = audio(&MFAudioFormat_PCM)?;
            pcm.SetUINT32(&MF_MT_AUDIO_BLOCK_ALIGNMENT, AUDIO_CHANNELS * 2)?;
            pcm.SetUINT32(&MF_MT_AUDIO_AVG_BYTES_PER_SECOND, AUDIO_RATE * AUDIO_CHANNELS * 2)?;
            mft.SetInputType(0, &pcm, 0)?;
            mft.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)?;
            mft.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)?;
            Ok(Self { mft, frames: 0, bitrate, _activated: activated })
        }
    }

    /// Encodes interleaved 16-bit PCM; timestamps follow the samples given so far.
    pub fn encode(&mut self, pcm: &[u8]) -> Result<Vec<Packet>> {
        let frames = pcm.len() as u64 / (AUDIO_CHANNELS as u64 * 2);
        unsafe {
            // The buffer is made, and its length set, from this; the copy is of all of `pcm`.
            let length = u32::try_from(pcm.len()).map_err(|_| windows::core::Error::from(windows::Win32::Foundation::E_INVALIDARG))?;
            let buffer = MFCreateMemoryBuffer(length)?;
            let mut data = std::ptr::null_mut();
            buffer.Lock(&mut data, None, None)?;
            std::ptr::copy_nonoverlapping(pcm.as_ptr(), data, pcm.len());
            buffer.Unlock()?;
            buffer.SetCurrentLength(length)?;
            let sample = MFCreateSample()?;
            sample.AddBuffer(&buffer)?;
            sample.SetSampleTime(self.frames as i64 * TICKS_PER_SECOND / AUDIO_RATE as i64)?;
            sample.SetSampleDuration(frames as i64 * TICKS_PER_SECOND / AUDIO_RATE as i64)?;
            self.frames += frames;
            self.mft.ProcessInput(0, &sample, 0)?;
        }
        self.collect()
    }

    /// The audio still inside the encoder.
    pub fn drain(&mut self) -> Result<Vec<Packet>> {
        unsafe { self.mft.ProcessMessage(MFT_MESSAGE_COMMAND_DRAIN, 0)? };
        self.collect()
    }

    fn collect(&mut self) -> Result<Vec<Packet>> {
        let mut packets = Vec::new();
        loop {
            match unsafe { pull(&self.mft, false, |data| data.into())? } {
                Pulled::Packet(packet) => packets.push(Packet { key: true, ..packet }),
                Pulled::FormatChanged => {}
                Pulled::NeedInput => return Ok(packets),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_HARDWARE;
    use windows::Win32::Graphics::Direct3D11::{
        D3D11_BIND_SHADER_RESOURCE, D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_SDK_VERSION,
        D3D11CreateDevice,
    };
    use windows::Win32::Graphics::Dxgi::{DXGI_MEMORY_SEGMENT_GROUP_LOCAL, DXGI_MEMORY_SEGMENT_GROUP_NON_LOCAL, IDXGIAdapter3};
    use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx};

    /// A hardware D3D11 device and a BGRA canvas with its converter, or `None` without a GPU
    /// video processor (a CI runner, for one).
    unsafe fn gpu(size: (u32, u32)) -> Option<(ID3D11Device, ID3D11Texture2D, Converter)> {
        unsafe {
            CoInitializeEx(None, COINIT_MULTITHREADED).ok().unwrap();
            let mut device = None;
            let flags = D3D11_CREATE_DEVICE_BGRA_SUPPORT;
            D3D11CreateDevice(None, D3D_DRIVER_TYPE_HARDWARE, Default::default(), flags, None, D3D11_SDK_VERSION, Some(&mut device), None, None)
                .ok()?;
            let device = device?;
            let desc = D3D11_TEXTURE2D_DESC {
                Width: size.0,
                Height: size.1,
                MipLevels: 1,
                ArraySize: 1,
                Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Usage: D3D11_USAGE_DEFAULT,
                BindFlags: (D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_SHADER_RESOURCE.0) as u32,
                CPUAccessFlags: 0,
                MiscFlags: 0,
            };
            let mut canvas = None;
            device.CreateTexture2D(&desc, None, Some(&mut canvas)).ok()?;
            let canvas = canvas?;
            // The video processor too, not only the shaders: the encoder tests need a GPU that has one.
            if let Err(e) = Processor::new(&device, size, size) {
                eprintln!("skipped, no GPU video processor: {e}");
                return None;
            }
            match Converter::new(&device, &canvas, size, size, 1) {
                Ok(converter) => Some((device, canvas, converter)),
                Err(e) => {
                    eprintln!("skipped, no GPU video processor: {e}");
                    None
                }
            }
        }
    }

    /// Encodes `frames` frames of the canvas and drains the encoder; returns the packets.
    fn encode(h264: &H264, converter: &Converter, frames: i64, fps: i64) -> Vec<Packet> {
        let (mut sent, mut packets) = (0, Vec::new());
        loop {
            match h264.next_event().unwrap() {
                VideoEvent::NeedInput if sent < frames => {
                    converter.convert(0).unwrap();
                    h264.push(converter.texture(0), sent * TICKS_PER_SECOND / fps, TICKS_PER_SECOND / fps).unwrap();
                    sent += 1;
                }
                VideoEvent::NeedInput => h264.drain().unwrap(),
                VideoEvent::HaveOutput => packets.extend(h264.pull().unwrap()),
                VideoEvent::Drained => return packets,
                VideoEvent::Other => {}
            }
        }
    }

    /// A GPU without a usable hardware encoder: the software encoder must still turn the canvas
    /// into H.264. Skipped where there is no GPU video processor (a CI runner, for one).
    #[test]
    fn software_encoder_encodes_the_canvas() {
        const SIZE: (u32, u32) = (320, 180);
        const FRAMES: i64 = 10;
        unsafe {
            let media = Media::start().unwrap();
            let Some((device, _, converter)) = gpu(SIZE) else { return };
            let activate = software_encoders().unwrap().into_iter().next().expect("no software H.264 encoder");
            let h264 = H264::open(&device, &activate, false, SIZE, 30, 1_000_000, EncoderOptions::default()).unwrap();
            let packets = encode(&h264, &converter, FRAMES, 30);
            assert_eq!(packets.len(), FRAMES as usize);
            assert!(packets[0].key);
            assert!(h264.format().is_ok());
            drop((h264, converter, media));
        }
    }

    /// The smallest region that can be drawn is recorded also without a hardware encoder.
    #[test]
    fn the_software_encoder_takes_the_smallest_region() {
        let region = crate::config::Region { x: 0, y: 0, width: 34, height: 34 };
        assert!(region.fit((1920, 1080)).is_some());
        unsafe {
            let media = Media::start().unwrap();
            let Some((device, ..)) = gpu((64, 64)) else { return };
            let activate = software_encoders().unwrap().into_iter().next().expect("no software H.264 encoder");
            let made = H264::open(&device, &activate, false, (region.width, region.height), 60, 1_000_000, EncoderOptions::default()).map(drop);
            assert!(made.is_ok(), "{made:?}");
            drop(media);
        }
    }

    /// The shaders give the picture the video processor gave, on a picture of every colour next to
    /// every other: the same but for rounding. Its pixels come in equal pairs side by side, where
    /// the shaders' average of each block and the left column an Intel card's processor takes
    /// agree; chroma only on an Intel card, as other makers' may filter it otherwise. Skipped where
    /// there is no GPU video processor (a CI runner, for one) or the shaders are not used.
    #[test]
    fn the_shaders_draw_what_the_video_processor_drew() {
        use super::super::nv12::{noise, read};
        const SIZE: (u32, u32) = (640, 360);
        unsafe {
            let Some((device, canvas, ours)) = gpu(SIZE) else { return };
            let (width, height) = (SIZE.0 as usize, SIZE.1 as usize);
            let mut bgra = noise(SIZE);
            for pair in bgra.as_chunks_mut::<8>().0 {
                pair.copy_within(0..4, 4);
            }
            device.GetImmediateContext().unwrap().UpdateSubresource(&canvas, 0, None, bgra.as_ptr().cast(), SIZE.0 * 4, 0);
            if !matches!(ours.by, By::Shaders(_)) {
                eprintln!("skipped, no shaders on this card");
                return;
            }
            let theirs = Converter::with(&device, &canvas, SIZE, SIZE, 1, None).unwrap();
            let [a, b] = [&ours, &theirs].map(|converter| {
                converter.convert(0).unwrap();
                read(&device, converter.texture(0), SIZE).unwrap()
            });
            let most = |range: std::ops::Range<usize>| range.map(|i| a[i].abs_diff(b[i])).max().unwrap();
            assert!(most(0..width * height) <= 1, "luma differs");
            let intel = device.cast::<IDXGIDevice>().unwrap().GetAdapter().unwrap().GetDesc().unwrap().VendorId == 0x8086;
            assert!(!intel || most(width * height..a.len()) <= 1, "chroma differs");
        }
    }

    /// GPU memory this process uses, local and shared, in bytes.
    unsafe fn gpu_memory(device: &ID3D11Device) -> u64 {
        unsafe {
            let adapter: IDXGIAdapter3 = device.cast::<IDXGIDevice>().unwrap().GetAdapter().unwrap().cast().unwrap();
            [DXGI_MEMORY_SEGMENT_GROUP_LOCAL, DXGI_MEMORY_SEGMENT_GROUP_NON_LOCAL]
                .iter()
                .map(|&group| {
                    let mut info = Default::default();
                    adapter.QueryVideoMemoryInfo(0, group, &mut info).unwrap();
                    info.CurrentUsage
                })
                .sum()
        }
    }

    /// Held by the tests that use the hardware encoder: one measures its memory, one its list.
    static HARDWARE: Mutex<()> = Mutex::new(());

    /// Every recording makes a new D3D device (its capture session's) and a new hardware
    /// encoder on it: once a recording is over, the encoder must let the device go, and with it
    /// every texture made on it. Needs a GPU with a hardware H.264 encoder:
    /// `cargo test --release -- --ignored`.
    #[test]
    #[ignore]
    fn hardware_encoders_give_their_memory_back() {
        const SIZE: (u32, u32) = (1920, 1080);
        let _alone = HARDWARE.lock().unwrap_or_else(|e| e.into_inner());
        unsafe {
            let media = Media::start().unwrap();
            // Measures; the devices below come and go.
            let Some((probe, ..)) = gpu((64, 64)) else { return };
            let mut used = Vec::new();
            for _ in 0..5 {
                let (device, _, converter) = gpu(SIZE).unwrap();
                let h264 = H264::new(&device, SIZE, 60, 12_000_000, EncoderOptions::default()).unwrap();
                if h264.events.is_none() {
                    eprintln!("skipped, no hardware H.264 encoder");
                    return;
                }
                let aac = Aac::new(AAC_BITRATE, false).unwrap();
                assert_eq!(encode(&h264, &converter, 30, 60).len(), 30);
                drop((h264, aac, converter, device));
                used.push(gpu_memory(&probe));
            }
            let grown = used[4].saturating_sub(used[0]) as f64 / (1 << 20) as f64;
            assert!(grown < 10.0, "GPU memory grew {grown:.0} MB over four more recordings: {used:?}");
            drop(media);
        }
    }

    /// A recording started while the last encoder still winds down (the replay buffer just turned
    /// off), or after one that hung, has an encoder of its own: given the same one, each took the
    /// other's frames, and the first to end shut it down for both. Needs a GPU with a hardware
    /// H.264 encoder: `cargo test --release -- --ignored`.
    #[test]
    #[ignore]
    fn two_recordings_at_once_have_an_encoder_each() {
        const SIZES: [(u32, u32); 2] = [(1280, 720), (1920, 1080)];
        let _alone = HARDWARE.lock().unwrap_or_else(|e| e.into_inner());
        unsafe {
            let media = Media::start().unwrap();
            let Some((device, _, small)) = gpu(SIZES[0]) else { return };
            let Some((other, _, large)) = gpu(SIZES[1]) else { return };
            let first = H264::new(&device, SIZES[0], 60, 6_000_000, EncoderOptions::default()).unwrap();
            let second = H264::new(&other, SIZES[1], 60, 12_000_000, EncoderOptions::default()).unwrap();
            assert_eq!(first.name, second.name, "one of them is the software encoder");
            assert!(LISTED.lock().unwrap().is_none(), "lent to both");
            assert_eq!(encode(&second, &large, 30, 60).len(), 30);
            drop(second);
            assert_eq!(encode(&first, &small, 30, 60).len(), 30, "ended with the other");
            drop((first, media));
            assert!(LISTED.lock().unwrap().is_some(), "not given back: the next recording lists them again");
        }
    }

    #[test]
    fn a_list_lent_to_a_recording_comes_back_for_the_next() {
        // A graphics card that does not exist, whose list only this test uses.
        let adapter = LUID { LowPart: 1, HighPart: -1 };
        let media = Media::start().unwrap();
        *LISTED.lock().unwrap() = Some(Listed { adapter, encoders: unsafe { software_encoders() }.unwrap(), _media: media });
        let take = || LISTED.lock().unwrap().take_if(|l| l.adapter == adapter);
        let lent = Lent(take());
        assert!(lent.0.is_some());
        assert!(take().is_none(), "lent twice");
        drop(lent);
        assert!(take().is_some(), "not given back");
        drop(Lent(None));
        assert!(take().is_none(), "one that failed came back");
    }

    #[test]
    fn a_windows_without_media_foundation_says_what_to_install() {
        assert!(load(w!("kernel32.dll")) && !load(w!("obs-lite-has-no-such.dll")));
        let text = missing().to_string();
        assert!(text.contains("Media Feature Pack") && text.contains("0x8007007E"), "{text}");
    }

    #[test]
    fn start_codes_become_lengths() {
        // An access unit delimiter after a 4-byte start code, an SPS after a 3-byte one, and a
        // slice followed by the zeros a stream may end with.
        let stream = [0, 0, 0, 1, 0x09, 0xF0, 0, 0, 1, 0x67, 0x64, 0, 0x28, 0, 0, 0, 1, 0x65, 0x88, 0x84, 0, 0];
        let units = nal_units(&stream);
        assert_eq!(units, [&[0x09, 0xF0][..], &[0x67, 0x64, 0, 0x28], &[0x65, 0x88, 0x84]]);
        let packet = length_prefixed(&stream, &units);
        assert_eq!(&packet[..], [0, 0, 0, 2, 0x09, 0xF0, 0, 0, 0, 4, 0x67, 0x64, 0, 0x28, 0, 0, 0, 3, 0x65, 0x88, 0x84]);
        // Without a start code at the front there is nothing to take apart.
        assert!(nal_units(&[0x65, 0x88, 0, 0, 1, 0x41]).is_empty());
        assert!(nal_units(&[]).is_empty());
    }

    #[test]
    fn the_decoder_configuration_holds_the_parameter_sets() {
        let (sps, pps, slice) = (&[0x67, 0x64, 0x00, 0x28, 0xAC][..], &[0x68, 0xEE, 0x3C, 0x80][..], &[0x65, 0x88][..]);
        let avcc = avc_config(&[sps, pps, slice]).unwrap();
        let header = [1, 0x64, 0x00, 0x28, 0xFF, 0xE1, 0, 5];
        let expected = [&header[..], sps, &[1, 0, 4], pps, &[0xFD, 0xF8, 0xF8, 0]].concat();
        assert_eq!(avcc, expected);
        // Main profile has no chroma format and bit depths.
        let main = [0x67, 0x4D, 0x00, 0x28];
        assert!(avc_config(&[&main, pps]).unwrap().ends_with(pps));
        // A frame without them gives none.
        assert!(avc_config(&[slice]).is_none());
        assert!(avc_config(&[sps]).is_none());
    }

    #[test]
    fn the_sps_says_the_colours_are_bt709() {
        // Quick Sync's SPS for 1920x1080: a VUI with the signal type (limited range) but no
        // colour description, and an emulation prevention byte (00 00 03).
        const QUICK_SYNC: &[u8] = &[0x27, 0x64, 0x00, 0x2A, 0xAC, 0x2B, 0x40, 0x3C, 0x01, 0x13, 0xF2, 0xE0, 0x28, 0x10, 0x00, 0x00, 0x03, 0x00, 0x10, 0x00, 0x00, 0x07, 0x8E, 0x84, 0x00, 0x04, 0x4A, 0xA0, 0x00, 0x01, 0x12, 0xA8, 0x8B, 0xDE, 0xF8, 0x3B, 0x43, 0x86, 0x54];
        const TAGGED: &[u8] = &[0x27, 0x64, 0x00, 0x2A, 0xAC, 0x2B, 0x40, 0x3C, 0x01, 0x13, 0xF2, 0xE0, 0x28, 0x40, 0x40, 0x40, 0x50, 0x00, 0x00, 0x03, 0x00, 0x10, 0x00, 0x00, 0x07, 0x8E, 0x84, 0x00, 0x04, 0x4A, 0xA0, 0x00, 0x01, 0x12, 0xA8, 0x8B, 0xDE, 0xF8, 0x3B, 0x43, 0x86, 0x54];
        // The same without the signal type, and without any VUI.
        const NO_SIGNAL: &[u8] = &[0x27, 0x64, 0x00, 0x2A, 0xAC, 0x2B, 0x40, 0x3C, 0x01, 0x13, 0xF2, 0xE0, 0x22, 0x00, 0x00, 0x03, 0x00, 0x02, 0x00, 0x00, 0x03, 0x00, 0xF1, 0xD0, 0x80, 0x00, 0x89, 0x54, 0x00, 0x00, 0x22, 0x55, 0x11, 0x7B, 0xDF, 0x07, 0x68, 0x70, 0xCA, 0x80];
        const NO_SIGNAL_TAGGED: &[u8] = &[0x27, 0x64, 0x00, 0x2A, 0xAC, 0x2B, 0x40, 0x3C, 0x01, 0x13, 0xF2, 0xE0, 0x2D, 0x40, 0x40, 0x40, 0x50, 0x00, 0x00, 0x03, 0x00, 0x10, 0x00, 0x00, 0x07, 0x8E, 0x84, 0x00, 0x04, 0x4A, 0xA0, 0x00, 0x01, 0x12, 0xA8, 0x8B, 0xDE, 0xF8, 0x3B, 0x43, 0x86, 0x54];
        const NO_VUI: &[u8] = &[0x27, 0x64, 0x00, 0x2A, 0xAC, 0x2B, 0x40, 0x3C, 0x01, 0x13, 0xF2, 0xA0];
        const NO_VUI_TAGGED: &[u8] = &[0x27, 0x64, 0x00, 0x2A, 0xAC, 0x2B, 0x40, 0x3C, 0x01, 0x13, 0xF2, 0xCD, 0x40, 0x40, 0x40, 0x40, 0x80];
        assert_eq!(bt709_sps(QUICK_SYNC).as_deref(), Some(TAGGED));
        assert_eq!(bt709_sps(NO_SIGNAL).as_deref(), Some(NO_SIGNAL_TAGGED));
        assert_eq!(bt709_sps(NO_VUI).as_deref(), Some(NO_VUI_TAGGED));
        // Said already, or cut short: left as it is.
        assert_eq!(bt709_sps(TAGGED), None);
        assert_eq!(bt709_sps(&QUICK_SYNC[..8]), None);
        assert_eq!(bt709_sps(&[0x67]), None);

        // In a keyframe only the SPS changes; other frames go through untouched.
        let (pps, slice) = (&[0x28, 0xEE, 0x3C, 0x80][..], &[0x25, 0x88][..]);
        assert_eq!(with_bt709(&[QUICK_SYNC, pps, slice], |units| units.concat()), [TAGGED, pps, slice].concat());
        assert_eq!(with_bt709(&[&[0x21, 0x9A][..]], |units| units.concat()), [0x21, 0x9A]);
    }

    /// What the encoders make, written by our MP4 writer, must play on Windows: Media
    /// Foundation's own reader decodes every frame and the sound. Skipped where there is no GPU
    /// video processor (a CI runner, for one).
    #[test]
    fn a_written_recording_plays_back_on_windows() {
        use windows::Win32::Media::MediaFoundation::{
            MF_SOURCE_READER_FIRST_AUDIO_STREAM, MF_SOURCE_READER_FIRST_VIDEO_STREAM, MF_SOURCE_READERF_ENDOFSTREAM,
            MFCreateSourceReaderFromURL,
        };
        use windows::core::HSTRING;

        use crate::fmp4::Mp4;
        use crate::media::Muxer;

        const SIZE: (u32, u32) = (640, 360);
        const FRAMES: i64 = 90;
        unsafe {
            let media = Media::start().unwrap();
            let Some((device, _, converter)) = gpu(SIZE) else { return };
            let activate = software_encoders().unwrap().into_iter().next().expect("no software H.264 encoder");
            let h264 = H264::open(&device, &activate, false, SIZE, 30, 1_000_000, EncoderOptions::default()).unwrap();
            let video = encode(&h264, &converter, FRAMES, 30);
            let format = h264.format().unwrap();
            // 3 s of 16-bit stereo silence.
            let mut aac = Aac::new(AAC_BITRATE, false).unwrap();
            let mut audio = aac.encode(&vec![0; AUDIO_RATE as usize * 4 * 3]).unwrap();
            audio.extend(aac.drain().unwrap());

            let dir = std::env::temp_dir().join(format!("obs-lite-mf-{}", std::process::id()));
            std::fs::create_dir_all(&dir).unwrap();
            let path = dir.join("out.mp4");
            let file = Mp4::create(&path, &format, Some(&crate::media::Audio { format: Format::aac(AAC_BITRATE), tracks: 1 }), 0).unwrap();
            let mut sound = audio.iter().peekable();
            for frame in &video {
                while let Some(block) = sound.next_if(|a| a.time <= frame.time) {
                    file.write(false, block).unwrap();
                }
                file.write(true, frame).unwrap();
            }
            for block in sound {
                file.write(false, block).unwrap();
            }
            file.finish().unwrap();

            let reader = MFCreateSourceReaderFromURL(&HSTRING::from(path.as_os_str()), None).unwrap();
            // Decoded to `subtype`: the frames, and the bytes they hold.
            let decode = |stream: u32, major: &GUID, subtype: &GUID| {
                let wanted = MFCreateMediaType().unwrap();
                wanted.SetGUID(&MF_MT_MAJOR_TYPE, major).unwrap();
                wanted.SetGUID(&MF_MT_SUBTYPE, subtype).unwrap();
                reader.SetCurrentMediaType(stream, None, &wanted).unwrap();
                let (mut frames, mut bytes) = (0, 0);
                loop {
                    let (mut flags, mut sample) = (0, None);
                    reader.ReadSample(stream, 0, None, Some(&mut flags), None, Some(&mut sample)).unwrap();
                    if flags & MF_SOURCE_READERF_ENDOFSTREAM.0 as u32 != 0 {
                        return (frames, bytes);
                    }
                    if let Some(sample) = sample {
                        frames += 1;
                        bytes += sample.GetTotalLength().unwrap() as usize;
                    }
                }
            };
            let (frames, _) = decode(MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32, &MFMediaType_Video, &MFVideoFormat_NV12);
            assert_eq!(frames, FRAMES);
            let (_, pcm) = decode(MF_SOURCE_READER_FIRST_AUDIO_STREAM.0 as u32, &MFMediaType_Audio, &MFAudioFormat_PCM);
            let seconds = pcm as f64 / (AUDIO_RATE * 4) as f64;
            assert!((2.9..3.2).contains(&seconds), "{seconds} s of sound");
            drop((reader, h264, converter, media));
            std::fs::remove_dir_all(dir).unwrap();
        }
    }
}
