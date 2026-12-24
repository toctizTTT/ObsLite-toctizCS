//! Display capture through DXGI Desktop Duplication, as OBS Studio's Display Capture does. Unlike
//! Windows Graphics Capture it also sees a game in exclusive full screen (an OpenGL game such as
//! Minecraft Java), which Windows Graphics Capture shows as one frozen picture. Window Capture uses
//! it too, while such a game fills its screen.

use std::error::Error;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{E_ACCESSDENIED, E_FAIL, HMODULE};
use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_UNKNOWN;
use windows::Win32::Graphics::Direct3D11::{
    D3D11_BIND_RENDER_TARGET, D3D11_BIND_SHADER_RESOURCE, D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_RESOURCE_MISC_GDI_COMPATIBLE,
    D3D11_SDK_VERSION, D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT, D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext,
    ID3D11Multithread, ID3D11Texture2D,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_R16G16B16A16_FLOAT, DXGI_MODE_ROTATION_IDENTITY, DXGI_MODE_ROTATION_UNSPECIFIED};
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory1, DXGI_ERROR_ACCESS_LOST, DXGI_ERROR_INVALID_CALL, DXGI_ERROR_NOT_CURRENTLY_AVAILABLE, DXGI_ERROR_NOT_FOUND, DXGI_ERROR_SESSION_DISCONNECTED,
    DXGI_ERROR_UNSUPPORTED, DXGI_ERROR_WAIT_TIMEOUT, DXGI_OUTDUPL_FRAME_INFO, DXGI_OUTDUPL_POINTER_SHAPE_INFO,
    DXGI_OUTDUPL_POINTER_SHAPE_TYPE_COLOR, DXGI_OUTDUPL_POINTER_SHAPE_TYPE_MASKED_COLOR, DXGI_OUTDUPL_POINTER_SHAPE_TYPE_MONOCHROME, IDXGIFactory1,
    DXGI_OUTPUT_DESC, IDXGIAdapter1, IDXGIOutput, IDXGIOutput1, IDXGIOutput5, IDXGIOutputDuplication, IDXGISurface1,
};
use windows::Win32::Graphics::Gdi::{CreateBitmap, DeleteObject, HMONITOR};
use windows::Win32::UI::HiDpi::{DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetThreadDpiAwarenessContext};
use windows::Win32::UI::WindowsAndMessaging::{
    CURSOR_SHOWING, CURSORINFO, CreateIconIndirect, DI_NORMAL, DestroyIcon, DrawIconEx, GetCursorInfo, GetIconInfo, HCURSOR, HICON,
    ICONINFO,
};
use windows::core::{HRESULT, Interface};

use super::capture::display_connected;
use super::encoder::Com;
use crate::i18n::tr;
use super::preview::Converter;

type BoxError = Box<dyn Error + Send + Sync>;

/// What a new picture is handed to: the device it is on, its context and the picture. The
/// picture is the duplication's own and stays as it is until the next one is handed on, so it can
/// be kept without a copy; it is changed only with the context's lock held.
pub type OnFrame = Box<dyn FnMut(&ID3D11Device, &ID3D11DeviceContext, &ID3D11Texture2D) -> Result<(), BoxError> + Send>;

/// A running duplication of one monitor, on its own thread.
pub struct Duplication {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<Result<(), String>>>,
}

impl Duplication {
    /// Starts duplicating `monitor`, at most `fps` pictures a second, each handed to `on_frame`;
    /// `on_end` runs when the thread ends. Fails when the monitor cannot be duplicated: Obs Lite
    /// runs on another graphics card than the screen's (some laptops), the screen is rotated, or
    /// too many apps are duplicating it.
    pub fn start(monitor: isize, fps: u32, cursor: bool, mut on_frame: OnFrame, on_end: Box<dyn FnOnce() + Send>) -> Result<Self, String> {
        let stop = Arc::new(AtomicBool::new(false));
        let (started, is_started) = mpsc::channel();
        let thread = thread::Builder::new()
            .name("display-capture".into())
            .spawn({
                let stop = stop.clone();
                move || {
                    let output = match open_soon(|| Output::open(HMONITOR(monitor as *mut _), None), &REFUSED_FOR_A_MOMENT) {
                        Ok(output) => output,
                        Err(e) => {
                            let busy = tr!(
                                "demasiadas aplicaciones capturan esta pantalla: cierra otra grabadora de pantalla",
                                "too many apps are capturing this screen: close another screen recorder"
                            );
                            let _ = started.send(Err(super::sys::explain(&e, &[(DXGI_ERROR_NOT_CURRENTLY_AVAILABLE, busy)])));
                            return Ok(());
                        }
                    };
                    let _ = started.send(Ok(()));
                    let result = run(output, fps, cursor, &stop, &mut || true, &mut on_frame);
                    on_end();
                    result
                }
            })
            .map_err(|e| e.to_string())?;
        match is_started.recv() {
            Ok(Ok(())) => Ok(Self { stop, thread: Some(thread) }),
            Ok(Err(e)) => {
                let _ = thread.join();
                Err(e)
            }
            Err(_) => Err(thread.join().err().map_or_else(|| "display capture ended".into(), |_| "display capture crashed".into())),
        }
    }

    /// The thread ended (an error, or stopped).
    pub fn is_finished(&self) -> bool {
        self.thread.as_ref().is_none_or(JoinHandle::is_finished)
    }

    /// Stops the thread and returns the error it ended with, if any.
    pub fn stop(mut self) -> Result<(), String> {
        self.end()
    }

    fn end(&mut self) -> Result<(), String> {
        self.stop.store(true, Ordering::Release);
        match self.thread.take() {
            Some(t) => t.join().unwrap_or_else(|_| Err("display capture crashed".into())),
            None => Ok(()),
        }
    }
}

impl Drop for Duplication {
    fn drop(&mut self) {
        let _ = self.end();
    }
}

/// What Windows answers while the secure desktop is shown or a game changes the screen's mode.
const REFUSED_FOR_A_MOMENT: [HRESULT; 3] = [E_ACCESSDENIED, DXGI_ERROR_ACCESS_LOST, DXGI_ERROR_SESSION_DISCONNECTED];

/// Tries `open` again for up to 300 ms while the error is one of `passing`: a recording started just
/// as a game goes full screen would be left, whole, with Windows Graphics Capture, which shows that
/// game as one frozen picture.
fn open_soon<T>(open: impl Fn() -> windows::core::Result<T>, passing: &[HRESULT]) -> windows::core::Result<T> {
    let until = Instant::now() + Duration::from_millis(300);
    loop {
        match open() {
            Err(e) if passing.contains(&e.code()) && Instant::now() < until => thread::sleep(Duration::from_millis(50)),
            opened => return opened,
        }
    }
}

/// A screen ready to be duplicated on the calling thread, on the device of another capture.
pub struct Screen((Output, IDXGIOutputDuplication));

impl Screen {
    /// Fails when `device` is not on the graphics card the screen is connected to, or as
    /// [`Duplication::start`] does.
    pub fn open_on(monitor: isize, device: &ID3D11Device) -> windows::core::Result<Self> {
        Output::open(HMONITOR(monitor as *mut _), Some(device)).map(Self)
    }

    /// Hands on new pictures, at most `fps` a second, until `stop` or until `keep` says no. `keep`
    /// is asked after each picture is taken and before it is handed on, so a picture taken once
    /// it says no is never handed on.
    pub fn run(self, fps: u32, cursor: bool, stop: &AtomicBool, keep: &mut dyn FnMut() -> bool, on_frame: &mut OnFrame) -> Result<(), String> {
        run(self.0, fps, cursor, stop, keep, on_frame)
    }
}

/// The monitor's output on the graphics card it is connected to, and a device on that card.
struct Output {
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    /// Held while the pointer is drawn: other threads use the same context.
    lock: ID3D11Multithread,
    output: IDXGIOutput1,
    monitor: HMONITOR,
    /// Where the monitor is on the desktop, to place the mouse pointer.
    origin: (i32, i32),
}

impl Output {
    /// Duplicates the screen again after Windows took it away (a new display mode, the secure
    /// desktop of a UAC prompt). The screen may have moved on the desktop meanwhile.
    fn duplicate_again(&mut self) -> windows::core::Result<IDXGIOutputDuplication> {
        unsafe {
            let desc = self.output.GetDesc()?;
            if desc.Rotation != DXGI_MODE_ROTATION_IDENTITY && desc.Rotation != DXGI_MODE_ROTATION_UNSPECIFIED {
                return Err(windows::core::Error::new(E_FAIL, "the screen was rotated"));
            }
            self.origin = (desc.DesktopCoordinates.left, desc.DesktopCoordinates.top);
            duplicate(&self.output, &self.device)
        }
    }

    /// On `device` if one is given (it must be on that card), else on a new one.
    fn open(monitor: HMONITOR, device: Option<&ID3D11Device>) -> windows::core::Result<(Self, IDXGIOutputDuplication)> {
        unsafe {
            let (adapter, output, desc) = find(monitor)?;
            if desc.Rotation != DXGI_MODE_ROTATION_IDENTITY && desc.Rotation != DXGI_MODE_ROTATION_UNSPECIFIED {
                return Err(windows::core::Error::new(DXGI_ERROR_UNSUPPORTED, "rotated screen"));
            }
            let (device, context) = match device {
                Some(device) => (device.clone(), device.GetImmediateContext()?),
                None => create_device(&adapter)?,
            };
            // The encoder and the screenshot use the device from other threads.
            let lock: ID3D11Multithread = context.cast()?;
            let _ = lock.SetMultithreadProtected(true);
            let output: IDXGIOutput1 = output.cast()?;
            let duplication = duplicate(&output, &device)?;
            let origin = (desc.DesktopCoordinates.left, desc.DesktopCoordinates.top);
            Ok((Self { device, context, lock, output, monitor, origin }, duplication))
        }
    }
}

/// Duplicates `output` in 8-bit BGRA. With the older `DuplicateOutput`, some pictures came in
/// 16-bit floating point now and then (an Intel Iris Xe with an older driver, even with HDR off):
/// read as BGRA they showed half the screen, twice as wide, in wrong colours, and the encoder
/// could not copy them (frames were repeated). `DuplicateOutput1`
/// converts them (that driver still sends some, which `copy` converts); it needs the thread to be per-monitor DPI aware, so it is made so for the call.
/// Where it fails (Windows 10 before 1803), the older call.
fn duplicate(output: &IDXGIOutput1, device: &ID3D11Device) -> windows::core::Result<IDXGIOutputDuplication> {
    if let Ok(output5) = output.cast::<IDXGIOutput5>() {
        let duplicated = unsafe {
            let previous = SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
            let duplicated = output5.DuplicateOutput1(device, 0, &[DXGI_FORMAT_B8G8R8A8_UNORM]);
            if !previous.is_invalid() {
                SetThreadDpiAwarenessContext(previous);
            }
            duplicated
        };
        if duplicated.is_ok() {
            return duplicated;
        }
    }
    unsafe { output.DuplicateOutput(device) }
}

/// A device on the graphics card `monitor` is connected to, which can duplicate that screen.
pub fn device_for(monitor: isize) -> windows::core::Result<(ID3D11Device, ID3D11DeviceContext)> {
    let (adapter, ..) = find(HMONITOR(monitor as *mut _))?;
    create_device(&adapter)
}

/// The graphics card `monitor` is connected to, its output there and that output's description.
fn find(monitor: HMONITOR) -> windows::core::Result<(IDXGIAdapter1, IDXGIOutput, DXGI_OUTPUT_DESC)> {
    unsafe {
        let factory: IDXGIFactory1 = CreateDXGIFactory1()?;
        let mut i = 0;
        while let Ok(adapter) = factory.EnumAdapters1(i) {
            i += 1;
            let mut j = 0;
            while let Ok(output) = adapter.EnumOutputs(j) {
                j += 1;
                let desc = output.GetDesc()?;
                if desc.Monitor == monitor {
                    return Ok((adapter, output, desc));
                }
            }
        }
        Err(windows::core::Error::new(DXGI_ERROR_NOT_FOUND, "screen not found"))
    }
}

fn create_device(adapter: &IDXGIAdapter1) -> windows::core::Result<(ID3D11Device, ID3D11DeviceContext)> {
    let (mut device, mut context) = (None, None);
    unsafe {
        D3D11CreateDevice(adapter, D3D_DRIVER_TYPE_UNKNOWN, HMODULE::default(), D3D11_CREATE_DEVICE_BGRA_SUPPORT, None, D3D11_SDK_VERSION, Some(&mut device), None, Some(&mut context))?;
    }
    Ok((device.expect("D3D11CreateDevice returned no device"), context.expect("D3D11CreateDevice returned no context")))
}

/// Hands on new pictures until `stop` or until `keep` says no, at most `fps` a second.
fn run(
    (mut output, duplication): (Output, IDXGIOutputDuplication),
    fps: u32,
    cursor: bool,
    stop: &AtomicBool,
    keep: &mut dyn FnMut() -> bool,
    on_frame: &mut OnFrame,
) -> Result<(), String> {
    let interval = Duration::from_secs_f64(1.0 / fps.max(1) as f64);
    let mut duplication = Some(duplication);
    // A new duplication's first picture can come before the desktop is in it (black).
    let mut have_image = false;
    let mut picture: Option<Com<ID3D11Texture2D>> = None;
    let timer = super::encoder::HiResTimer::new();
    let mut converter = None;
    let mut pointer = Pointer::default();
    let mut next = Instant::now();
    // Invalid calls since the last picture.
    let mut invalid_calls = 0;
    while !stop.load(Ordering::Acquire) {
        let now = Instant::now();
        if next > now {
            // At most 100 ms at a time: a stop is seen soon even at a few frames a second.
            timer.sleep((next - now).min(Duration::from_millis(100)));
            continue;
        }
        // Lost when the screen changes mode (a game going full screen), or the secure desktop
        // (a UAC prompt) is shown: duplicated again once Windows allows it.
        let Some(dup) = duplication.as_ref() else {
            // Unplugged: the capture ends, as a closed window's does.
            if !display_connected(output.monitor.0 as isize) || !keep() {
                return Ok(());
            }
            match output.duplicate_again() {
                Ok(d) => (duplication, have_image) = (Some(d), false),
                Err(e) if [E_ACCESSDENIED, DXGI_ERROR_ACCESS_LOST, DXGI_ERROR_UNSUPPORTED, DXGI_ERROR_NOT_CURRENTLY_AVAILABLE, DXGI_ERROR_SESSION_DISCONNECTED].contains(&e.code()) => {
                    next = now + Duration::from_millis(250);
                }
                Err(e) => return Err(e.to_string()),
            }
            continue;
        };
        let mut info = DXGI_OUTDUPL_FRAME_INFO::default();
        let mut resource = None;
        // Looked for without waiting, as OBS Studio does: waits one after another kept the device's
        // lock, and the frame producer and the encoder, on the same device, waited for it, at times
        // for hundreds of milliseconds, and frames were lost.
        match unsafe { dup.AcquireNextFrame(0, &mut info, &mut resource) } {
            Ok(()) => {}
            // Looked for again a step later, on the same steady steps as the pictures (a step from
            // now if it fell behind).
            Err(e) if e.code() == DXGI_ERROR_WAIT_TIMEOUT => {
                next += interval;
                if next <= now {
                    next = now + interval;
                }
                continue;
            }
            // Also an invalid call for a duplication made while the screen was still changing mode
            // (unless it keeps coming). Made again after a moment: while a game changes mode, it
            // can be lost again at once.
            Err(e) if e.code() == DXGI_ERROR_ACCESS_LOST || (e.code() == DXGI_ERROR_INVALID_CALL && invalid_calls < 20) => {
                invalid_calls += u32::from(e.code() == DXGI_ERROR_INVALID_CALL);
                duplication = None;
                next = Instant::now() + Duration::from_millis(50);
                continue;
            }
            Err(e) => return Err(e.to_string()),
        }
        let acquired = Instant::now();
        invalid_calls = 0;
        // A new pointer shape comes with the picture it appears in, until the frame is released.
        if cursor && info.PointerShapeBufferSize > 0 {
            pointer.take_shape(dup, info.PointerShapeBufferSize);
        }
        // Asked after the picture was taken: one taken when it no longer applies is not used.
        if !keep() {
            let _ = unsafe { dup.ReleaseFrame() };
            return Ok(());
        }
        // Only the pointer moved, and it is not drawn (or there is no desktop picture yet):
        // nothing new to show.
        if info.LastPresentTime == 0 && !(cursor && have_image) {
            let _ = unsafe { dup.ReleaseFrame() };
            continue;
        }
        have_image = true;
        // The picture is changed whole while no other thread uses the context: a screenshot
        // reading it in between would get it without the pointer.
        unsafe { output.lock.Enter() };
        let copied = resource.ok_or_else(|| "no picture".into()).and_then(|r| copy(&output, &r.cast()?, &mut picture, &mut converter));
        // Held as short as possible: Windows waits for it to draw the next desktop picture.
        let _ = unsafe { dup.ReleaseFrame() };
        if matches!(copied, Ok(true)) && cursor {
            // A pointer that cannot be drawn leaves the picture without it.
            let _ = pointer.draw(&picture.as_ref().expect("set by copy").0, &output);
        }
        unsafe { output.lock.Leave() };
        // A picture in another format was left out: as if the screen had not changed.
        if !copied.map_err(|e: BoxError| e.to_string())? {
            continue;
        }
        let picture = &picture.as_ref().expect("set by copy").0;
        on_frame(&output.device, &output.context, picture).map_err(|e| e.to_string())?;
        // Steady steps; after a hold-up (a slow picture, the thread held up), a step from now.
        next += interval;
        if next < acquired {
            next = acquired + interval;
        }
    }
    Ok(())
}

/// Copies the desktop picture into `picture`, made (again) when its size changes. Our own copy
/// can be drawn on with GDI, for the pointer. Everything after capture reads 8-bit BGRA: a 16-bit
/// floating point picture (see `duplicate`) is converted, by a `converter` made the first time one
/// comes. Says whether it copied: a picture in any other format, or one that could not be
/// converted, is left out.
fn copy(output: &Output, desktop: &ID3D11Texture2D, picture: &mut Option<Com<ID3D11Texture2D>>, converter: &mut Option<Option<Converter>>) -> Result<bool, BoxError> {
    let mut desc = D3D11_TEXTURE2D_DESC::default();
    unsafe { desktop.GetDesc(&mut desc) };
    let wide = desc.Format == DXGI_FORMAT_R16G16B16A16_FLOAT;
    if desc.Format != DXGI_FORMAT_B8G8R8A8_UNORM && !wide {
        return Ok(false);
    }
    desc.Format = DXGI_FORMAT_B8G8R8A8_UNORM;
    let same = picture.as_ref().is_some_and(|p| {
        let mut have = D3D11_TEXTURE2D_DESC::default();
        unsafe { p.0.GetDesc(&mut have) };
        (have.Width, have.Height, have.Format) == (desc.Width, desc.Height, desc.Format)
    });
    if !same {
        desc.Usage = D3D11_USAGE_DEFAULT;
        desc.BindFlags = (D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_SHADER_RESOURCE.0) as u32;
        desc.CPUAccessFlags = 0;
        desc.MiscFlags = D3D11_RESOURCE_MISC_GDI_COMPATIBLE.0 as u32;
        (desc.MipLevels, desc.ArraySize) = (1, 1);
        let mut texture = None;
        unsafe { output.device.CreateTexture2D(&desc, None, Some(&mut texture))? };
        *picture = Some(Com(texture.expect("CreateTexture2D returned no texture")));
    }
    let picture = &picture.as_ref().expect("set above").0;
    if !wide {
        unsafe { output.context.CopyResource(picture, desktop) };
        return Ok(true);
    }
    let Some(converter) = converter.get_or_insert_with(|| Converter::new(&output.device)) else {
        return Ok(false);
    };
    Ok(converter.convert(&output.device, &output.context, desktop, picture).is_ok())
}

/// The mouse pointer, drawn by us: duplication leaves it out of the picture.
#[derive(Default)]
struct Pointer {
    /// The pointer as Windows draws it, from the duplication. `GetCursorInfo`'s is the pointer's
    /// own picture, 32 pixels: without the size chosen in Settings › Accessibility › Mouse pointer,
    /// nor the screen's scaling, so a large pointer was recorded small (#346).
    drawn: Option<Shape>,
    /// Until the duplication has given one: the last pointer shape and its hot spot, which
    /// Windows only gives with two bitmaps to free.
    shape: Option<(HCURSOR, (i32, i32))>,
    /// Where the duplication's pointer shapes are read into.
    buffer: Vec<u8>,
}

/// A pointer shape made into an icon, and its hot spot.
struct Shape {
    icon: HICON,
    hot: (i32, i32),
}

impl Drop for Shape {
    fn drop(&mut self) {
        let _ = unsafe { DestroyIcon(self.icon) };
    }
}

impl Pointer {
    /// Reads the new pointer shape of the frame `duplication` holds, `size` bytes. One that cannot
    /// be read or made into an icon leaves the last one.
    fn take_shape(&mut self, duplication: &IDXGIOutputDuplication, size: u32) {
        self.buffer.resize(size as usize, 0);
        let (mut needed, mut info) = (0, DXGI_OUTDUPL_POINTER_SHAPE_INFO::default());
        if unsafe { duplication.GetFramePointerShape(size, self.buffer.as_mut_ptr().cast(), &mut needed, &mut info) }.is_err() {
            return;
        }
        let Some(bitmaps) = icon_bitmaps(info.Type, (info.Width, info.Height), info.Pitch as usize, &self.buffer) else { return };
        let hot = (info.HotSpot.x, info.HotSpot.y);
        if let Some(icon) = make_icon(&bitmaps, hot) {
            self.drawn = Some(Shape { icon, hot });
        }
    }

    fn draw(&mut self, picture: &ID3D11Texture2D, output: &Output) -> windows::core::Result<()> {
        let mut info = CURSORINFO { cbSize: size_of::<CURSORINFO>() as u32, ..Default::default() };
        unsafe { GetCursorInfo(&mut info)? };
        if info.flags.0 & CURSOR_SHOWING.0 == 0 || info.hCursor.is_invalid() {
            return Ok(());
        }
        let (icon, hot) = match (&self.drawn, self.shape) {
            (Some(drawn), _) => (drawn.icon, drawn.hot),
            (None, Some((shape, hot))) if shape == info.hCursor => (HICON(shape.0), hot),
            (None, _) => {
                let mut icon = ICONINFO::default();
                unsafe { GetIconInfo(HICON(info.hCursor.0), &mut icon)? };
                unsafe {
                    let _ = DeleteObject(icon.hbmMask.into());
                    let _ = DeleteObject(icon.hbmColor.into());
                }
                let hot = (icon.xHotspot as i32, icon.yHotspot as i32);
                self.shape = Some((info.hCursor, hot));
                (HICON(info.hCursor.0), hot)
            }
        };
        let (x, y) = (info.ptScreenPos.x - output.origin.0 - hot.0, info.ptScreenPos.y - output.origin.1 - hot.1);
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        unsafe { picture.GetDesc(&mut desc) };
        // On another screen: no need to draw (pointers are at most 256 pixels).
        if x >= desc.Width as i32 || y >= desc.Height as i32 || x + 256 <= 0 || y + 256 <= 0 {
            return Ok(());
        }
        let surface: IDXGISurface1 = picture.cast()?;
        unsafe {
            // No other thread may use the context until the GDI drawing is handed back.
            output.lock.Enter();
            let drawn = surface.GetDC(false).and_then(|dc| {
                // At the icon's own size, which for the duplication's shape is the size on screen.
                let drawn = DrawIconEx(dc, x, y, icon, 0, 0, 0, None, DI_NORMAL);
                surface.ReleaseDC(None).and(drawn)
            });
            output.lock.Leave();
            drawn
        }
    }
}

/// A pointer shape as GDI icon bitmaps: the 1-bit mask, with rows padded to 2 bytes, its height
/// in rows, and the 32-bit colour picture, if any.
#[derive(Debug, PartialEq)]
struct IconBitmaps {
    width: u32,
    mask: Vec<u8>,
    mask_rows: u32,
    color: Option<Vec<u8>>,
}

/// The icon bitmaps for a duplication pointer shape of `kind`, `size` pixels (a monochrome shape's
/// height counts its two masks), rows `pitch` bytes apart in `data`. GDI draws an icon as
/// `(screen AND mask) XOR colour`, or with the colour's alpha where it has one.
fn icon_bitmaps(kind: u32, (width, height): (u32, u32), pitch: usize, data: &[u8]) -> Option<IconBitmaps> {
    let (w, h) = (width as usize, height as usize);
    let mask_pitch = w.div_ceil(16) * 2;
    let row = |y: usize, bytes: usize| data.get(y * pitch..y * pitch + bytes);
    if w == 0 || h == 0 || w > 256 || h > 512 {
        return None;
    }
    if kind == DXGI_OUTDUPL_POINTER_SHAPE_TYPE_MONOCHROME.0 as u32 {
        // The AND mask over the XOR mask, as a monochrome icon's mask is.
        let mut mask = vec![0; mask_pitch * h];
        for y in 0..h {
            let bytes = w.div_ceil(8);
            mask[y * mask_pitch..y * mask_pitch + bytes].copy_from_slice(row(y, bytes)?);
        }
        return Some(IconBitmaps { width, mask, mask_rows: height, color: None });
    }
    let masked = match kind {
        k if k == DXGI_OUTDUPL_POINTER_SHAPE_TYPE_COLOR.0 as u32 => false,
        k if k == DXGI_OUTDUPL_POINTER_SHAPE_TYPE_MASKED_COLOR.0 as u32 => true,
        _ => return None,
    };
    let mut mask = vec![0; mask_pitch * h];
    let mut pixels = Vec::with_capacity(w * h * 4);
    for y in 0..h {
        let source = row(y, w * 4)?;
        if masked {
            // An alpha of 255 means: XOR with the screen; 0: replace it. Without alpha in the
            // colour, GDI uses the mask.
            for (x, pixel) in source.as_chunks::<4>().0.iter().enumerate() {
                if pixel[3] == 0xff {
                    mask[y * mask_pitch + x / 8] |= 0x80 >> (x % 8);
                }
                pixels.extend_from_slice(&[pixel[0], pixel[1], pixel[2], 0]);
            }
        } else {
            pixels.extend_from_slice(source);
        }
    }
    Some(IconBitmaps { width, mask, mask_rows: height, color: Some(pixels) })
}

/// An icon of `bitmaps` with its hot spot at `hot`.
fn make_icon(bitmaps: &IconBitmaps, hot: (i32, i32)) -> Option<HICON> {
    let rows = bitmaps.mask_rows as i32;
    unsafe {
        let mask = CreateBitmap(bitmaps.width as i32, rows, 1, 1, Some(bitmaps.mask.as_ptr().cast()));
        let color = bitmaps.color.as_ref().map(|c| CreateBitmap(bitmaps.width as i32, rows, 1, 32, Some(c.as_ptr().cast())));
        let info = ICONINFO {
            fIcon: false.into(),
            xHotspot: hot.0.max(0) as u32,
            yHotspot: hot.1.max(0) as u32,
            hbmMask: mask,
            hbmColor: color.unwrap_or_default(),
        };
        let icon = (!mask.is_invalid() && color.is_none_or(|c| !c.is_invalid())).then(|| CreateIconIndirect(&info).ok()).flatten();
        let _ = DeleteObject(mask.into());
        if let Some(color) = color {
            let _ = DeleteObject(color.into());
        }
        icon
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::AtomicU32;

    use windows::Win32::Graphics::Gdi::{MONITOR_DEFAULTTOPRIMARY, MonitorFromPoint};
    use windows::Win32::Foundation::POINT;

    use super::*;

    #[test]
    fn a_screen_refused_for_a_moment_is_tried_again() {
        let tries = std::cell::Cell::new(0);
        let open = |refused: i32, code: HRESULT| {
            tries.set(0);
            open_soon(|| {
                tries.set(tries.get() + 1);
                if tries.get() <= refused { Err(windows::core::Error::from(code)) } else { Ok(()) }
            }, &REFUSED_FOR_A_MOMENT)
        };
        assert!(open(2, DXGI_ERROR_ACCESS_LOST).is_ok());
        // Another graphics card's screen, or a rotated one: at once the other way.
        assert!(open(1, DXGI_ERROR_UNSUPPORTED).is_err() && tries.get() == 1);
        let before = Instant::now();
        assert!(open(i32::MAX, E_ACCESSDENIED).is_err());
        assert!(before.elapsed() < Duration::from_secs(2), "the window waits for it");
    }

    #[test]
    fn pointer_shapes_become_icon_bitmaps() {
        // Monochrome, 3 pixels wide: the AND rows over the XOR rows, padded to 2 bytes a row.
        let mono = icon_bitmaps(DXGI_OUTDUPL_POINTER_SHAPE_TYPE_MONOCHROME.0 as u32, (3, 2), 4, &[0xa0, 9, 9, 9, 0x40, 9, 9, 9]).unwrap();
        assert_eq!(mono, IconBitmaps { width: 3, mask: vec![0xa0, 0, 0x40, 0], mask_rows: 2, color: None });
        // Colour: the picture as it is, with nothing of the screen kept.
        let pixels = [1, 2, 3, 255, 4, 5, 6, 0];
        let color = icon_bitmaps(DXGI_OUTDUPL_POINTER_SHAPE_TYPE_COLOR.0 as u32, (2, 1), 8, &pixels).unwrap();
        assert_eq!(color, IconBitmaps { width: 2, mask: vec![0, 0], mask_rows: 1, color: Some(pixels.to_vec()) });
        // Masked colour: an alpha of 255 XORs with the screen, so its bit is set in the mask.
        let masked = icon_bitmaps(DXGI_OUTDUPL_POINTER_SHAPE_TYPE_MASKED_COLOR.0 as u32, (2, 1), 8, &pixels).unwrap();
        assert_eq!(masked, IconBitmaps { width: 2, mask: vec![0x80, 0], mask_rows: 1, color: Some(vec![1, 2, 3, 0, 4, 5, 6, 0]) });
        // A shape cut short, or of no size, is not used.
        assert_eq!(icon_bitmaps(DXGI_OUTDUPL_POINTER_SHAPE_TYPE_COLOR.0 as u32, (2, 2), 8, &pixels), None);
        assert_eq!(icon_bitmaps(DXGI_OUTDUPL_POINTER_SHAPE_TYPE_COLOR.0 as u32, (0, 0), 0, &[]), None);
    }

    /// Draws `bitmaps` as an icon over a row of `screen` pixels (BGRA) and gives the row back.
    fn drawn_over(bitmaps: &IconBitmaps, screen: &[[u8; 4]]) -> Vec<[u8; 4]> {
        use windows::Win32::Graphics::Gdi::{
            BITMAPINFO, BITMAPINFOHEADER, CreateCompatibleDC, CreateDIBSection, DIB_RGB_COLORS, DeleteDC, GdiFlush, SelectObject,
        };
        let icon = make_icon(bitmaps, (0, 0)).unwrap();
        unsafe {
            let dc = CreateCompatibleDC(None);
            let header = BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: screen.len() as i32,
                biHeight: -1,
                biPlanes: 1,
                biBitCount: 32,
                ..Default::default()
            };
            let info = BITMAPINFO { bmiHeader: header, ..Default::default() };
            let mut bits = std::ptr::null_mut();
            let target = CreateDIBSection(Some(dc), &info, DIB_RGB_COLORS, &mut bits, None, 0).unwrap();
            let pixels = std::slice::from_raw_parts_mut(bits.cast::<[u8; 4]>(), screen.len());
            pixels.copy_from_slice(screen);
            let old = SelectObject(dc, target.into());
            DrawIconEx(dc, 0, 0, icon, 0, 0, 0, None, DI_NORMAL).unwrap();
            let _ = GdiFlush();
            let drawn = pixels.iter().map(|p| [p[0], p[1], p[2], 0]).collect();
            SelectObject(dc, old);
            let _ = (DeleteObject(target.into()), DeleteDC(dc), DestroyIcon(icon));
            drawn
        }
    }

    #[test]
    fn pointer_shapes_are_drawn_as_windows_draws_them() {
        let screen = [[10, 20, 30, 0]; 4];
        // Monochrome, AND then XOR bits: kept, inverted, black, white.
        let mono = icon_bitmaps(DXGI_OUTDUPL_POINTER_SHAPE_TYPE_MONOCHROME.0 as u32, (4, 2), 1, &[0b1100_0000, 0b0101_0000]).unwrap();
        assert_eq!(drawn_over(&mono, &screen), [[10, 20, 30, 0], [245, 235, 225, 0], [0, 0, 0, 0], [255, 255, 255, 0]]);
        // Masked colour: replaced, then XORed with the screen.
        let masked = icon_bitmaps(DXGI_OUTDUPL_POINTER_SHAPE_TYPE_MASKED_COLOR.0 as u32, (2, 1), 8, &[1, 2, 3, 0, 255, 255, 255, 255]).unwrap();
        assert_eq!(drawn_over(&masked, &screen[..2]), [[1, 2, 3, 0], [245, 235, 225, 0]]);
        // Colour: opaque pixels replace the screen, clear ones keep it.
        let color = icon_bitmaps(DXGI_OUTDUPL_POINTER_SHAPE_TYPE_COLOR.0 as u32, (2, 1), 8, &[1, 2, 3, 255, 0, 0, 0, 0]).unwrap();
        assert_eq!(drawn_over(&color, &screen[..2]), [[1, 2, 3, 0], [10, 20, 30, 0]]);
    }

    #[test]
    fn a_display_is_duplicated_with_the_pointer() {
        // Skipped where the screen cannot be duplicated (CI runners, a remote session).
        let monitor = unsafe { MonitorFromPoint(POINT::default(), MONITOR_DEFAULTTOPRIMARY) };
        let frames = Arc::new(AtomicU32::new(0));
        let size = Arc::new(std::sync::Mutex::new((0, 0)));
        let on_frame: OnFrame = Box::new({
            let (frames, size) = (frames.clone(), size.clone());
            move |_: &_, _: &_, texture: &ID3D11Texture2D| {
                let mut desc = D3D11_TEXTURE2D_DESC::default();
                unsafe { texture.GetDesc(&mut desc) };
                *size.lock().unwrap() = (desc.Width, desc.Height);
                frames.fetch_add(1, Ordering::Relaxed);
                Ok(())
            }
        });
        let ended = Arc::new(AtomicBool::new(false));
        let on_end = Box::new({
            let ended = ended.clone();
            move || ended.store(true, Ordering::Release)
        });
        let Ok(duplication) = Duplication::start(monitor.0 as isize, 30, true, on_frame, on_end) else {
            return eprintln!("skipped, the screen cannot be duplicated here");
        };
        // The first picture comes at once, even on a still screen.
        let deadline = Instant::now() + Duration::from_secs(3);
        while frames.load(Ordering::Relaxed) == 0 && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(20));
        }
        assert!(!duplication.is_finished());
        assert_eq!(duplication.stop(), Ok(()));
        assert!(ended.load(Ordering::Acquire));
        assert!(frames.load(Ordering::Relaxed) >= 1);
        let (w, h) = *size.lock().unwrap();
        assert!(w > 0 && h > 0);
    }
}
