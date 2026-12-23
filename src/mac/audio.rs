//! Audio capture: desktop audio (all of it, all but one application, or one application alone)
//! through ScreenCaptureKit, and microphones through an Audio Queue; 48 kHz stereo f32.

use std::error::Error;
use std::ffi::c_void;
use std::ptr::NonNull;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use objc2::AllocAnyThread;
use objc2_audio_toolbox::{
    AudioQueueAllocateBuffer, AudioQueueBufferRef, AudioQueueDispose, AudioQueueEnqueueBuffer, AudioQueueNewInput, AudioQueueRef,
    AudioQueueSetProperty, AudioQueueStart, AudioQueueStop, kAudioQueueProperty_CurrentDevice,
};
use objc2_core_audio::{
    AudioObjectGetPropertyData, AudioObjectGetPropertyDataSize, AudioObjectID, AudioObjectPropertyAddress, kAudioDevicePropertyDeviceUID,
    kAudioDevicePropertyScopeInput, kAudioDevicePropertyStreamConfiguration, kAudioHardwarePropertyDefaultInputDevice,
    kAudioHardwarePropertyDevices, kAudioObjectPropertyElementMain, kAudioObjectPropertyName, kAudioObjectPropertyScopeGlobal,
    kAudioObjectSystemObject,
};
use objc2_core_audio_types::{
    AudioBuffer, AudioBufferList, AudioStreamBasicDescription, AudioStreamPacketDescription, AudioTimeStamp, kAudioFormatFlagIsFloat,
    kAudioFormatFlagIsPacked, kAudioFormatLinearPCM,
};
use objc2_core_foundation::{CFRetained, CFString};
use objc2_core_media::{CMBlockBuffer, CMSampleBuffer, CMTime, CMTimeFlags};
use objc2_foundation::NSArray;
use objc2_screen_capture_kit::{SCContentFilter, SCStreamConfiguration, SCStreamOutputType};

use super::sck;
use crate::audio::{CHANNELS, Device, InputKind, InputShared, SAMPLE_RATE};
use crate::i18n::tr;

/// With nothing captured for this long, the meter drops to zero.
const SILENT_AFTER: Duration = Duration::from_millis(100);
/// How often a microphone in use is checked to still be the one to record, and for how long it has
/// to send nothing before it is looked for.
const CHECK_EVERY: Duration = Duration::from_secs(1);

/// Microphones (and other inputs); desktop audio has no devices to choose from.
pub fn list_devices(kind: InputKind) -> Vec<Device> {
    if kind != InputKind::Microphone {
        return Vec::new();
    }
    let Some(devices) = property_list::<AudioObjectID>(kAudioObjectSystemObject as u32, kAudioHardwarePropertyDevices, kAudioObjectPropertyScopeGlobal)
    else {
        return Vec::new();
    };
    devices
        .into_iter()
        .filter(|&d| input_channels(d) > 0)
        .filter_map(|d| Some(Device { id: string_property(d, kAudioDevicePropertyDeviceUID)?, name: string_property(d, kAudioObjectPropertyName)? }))
        .collect()
}

/// Captures `kind`: from the microphone `device_id` (the default one when `None`), or desktop
/// audio.
pub fn capture(kind: InputKind, device_id: Option<&str>, shared: &InputShared) -> Result<(), Box<dyn Error>> {
    match kind {
        InputKind::Microphone => microphone(device_id, shared),
        _ => desktop(kind, shared),
    }
}

fn address(selector: u32, scope: u32) -> AudioObjectPropertyAddress {
    AudioObjectPropertyAddress { mSelector: selector, mScope: scope, mElement: kAudioObjectPropertyElementMain }
}

/// A property that is a list of `T`.
fn property_list<T: Copy + Default>(object: AudioObjectID, selector: u32, scope: u32) -> Option<Vec<T>> {
    let mut address = address(selector, scope);
    let mut size = 0u32;
    if unsafe { AudioObjectGetPropertyDataSize(object, NonNull::from(&mut address), 0, std::ptr::null(), NonNull::from(&mut size)) } != 0 {
        return None;
    }
    let mut items = vec![T::default(); size as usize / size_of::<T>()];
    if items.is_empty() {
        return Some(items);
    }
    let status = unsafe {
        AudioObjectGetPropertyData(object, NonNull::from(&mut address), 0, std::ptr::null(), NonNull::from(&mut size), NonNull::from(&mut items[..]).cast())
    };
    (status == 0).then(|| {
        items.truncate(size as usize / size_of::<T>());
        items
    })
}

fn string_property(object: AudioObjectID, selector: u32) -> Option<String> {
    let mut address = address(selector, kAudioObjectPropertyScopeGlobal);
    let mut value: *const CFString = std::ptr::null();
    let mut size = size_of::<*const CFString>() as u32;
    let status = unsafe {
        AudioObjectGetPropertyData(object, NonNull::from(&mut address), 0, std::ptr::null(), NonNull::from(&mut size), NonNull::from(&mut value).cast())
    };
    let value = NonNull::new(value.cast_mut()).filter(|_| status == 0)?;
    Some(unsafe { CFRetained::from_raw(value) }.to_string())
}

/// How many input channels a device has (none for an output-only one).
fn input_channels(device: AudioObjectID) -> u32 {
    let Some(words) = property_list::<u32>(device, kAudioDevicePropertyStreamConfiguration, kAudioDevicePropertyScopeInput) else { return 0 };
    // An AudioBufferList: the number of buffers, then each buffer's channels, size and data
    // pointer (16 bytes).
    let Some(&count) = words.first() else { return 0 };
    let buffers = (count as usize).min(words.len().saturating_sub(2) / 4);
    (0..buffers).map(|i| words[2 + i * 4]).sum()
}

/// The device the system records from by default.
fn default_input() -> Option<AudioObjectID> {
    let devices = property_list::<AudioObjectID>(kAudioObjectSystemObject as u32, kAudioHardwarePropertyDefaultInputDevice, kAudioObjectPropertyScopeGlobal)?;
    // 0 (`kAudioObjectUnknown`) when there is none.
    devices.first().copied().filter(|&device| device != 0)
}

/// The device with `uid`, if it is still there.
fn device_with_uid(uid: &str) -> Option<AudioObjectID> {
    property_list::<AudioObjectID>(kAudioObjectSystemObject as u32, kAudioHardwarePropertyDevices, kAudioObjectPropertyScopeGlobal)?
        .into_iter()
        .find(|&d| string_property(d, kAudioDevicePropertyDeviceUID).as_deref() == Some(uid))
}

/// What the Audio Queue's callback reaches.
struct Mic<'a> {
    shared: &'a InputShared,
    /// Channels the queue records (1 or 2): one is copied to both sides.
    channels: usize,
    /// When the last block arrived (ms since `start`).
    last: AtomicU64,
    start: Instant,
}

unsafe extern "C-unwind" fn recorded(
    user: *mut c_void,
    queue: AudioQueueRef,
    buffer: AudioQueueBufferRef,
    _time: NonNull<AudioTimeStamp>,
    _packets: u32,
    _descriptions: *const AudioStreamPacketDescription,
) {
    let mic = unsafe { &*(user as *const Mic) };
    let block = unsafe { &*buffer };
    let samples = unsafe { std::slice::from_raw_parts(block.mAudioData.as_ptr() as *const f32, block.mAudioDataByteSize as usize / 4) };
    let stereo = if mic.channels == 1 { samples.iter().flat_map(|&s| [s, s]).collect() } else { samples.to_vec() };
    if !mic.shared.stopped() && !stereo.is_empty() {
        mic.shared.deliver(stereo);
        mic.last.store(mic.start.elapsed().as_millis() as u64, Ordering::Release);
    }
    if !mic.shared.stopped() {
        unsafe { AudioQueueEnqueueBuffer(queue, buffer, 0, std::ptr::null()) };
    }
}

fn microphone(device_id: Option<&str>, shared: &InputShared) -> Result<(), Box<dyn Error>> {
    // Denied, an Audio Queue still runs and records silence: say so instead.
    let audio = unsafe { objc2_av_foundation::AVMediaTypeAudio }.ok_or("no audio media type")?;
    super::media_access(
        audio,
        tr!(
            "Obs Lite no tiene acceso al micrófono: actívalo en Ajustes del Sistema > Privacidad y seguridad > Micrófono",
            "Obs Lite has no access to the microphone: turn it on in System Settings > Privacy & Security > Microphone"
        ),
        || shared.stopped(),
    )?;
    // Opened again when it is no longer the one to record.
    while !shared.stopped() {
        record(device_id, shared)?;
    }
    Ok(())
}

/// Records the microphone until told to stop, or until another one is to be recorded: the default
/// one changed, or it was unplugged (and maybe plugged in again).
fn record(device_id: Option<&str>, shared: &InputShared) -> Result<(), Box<dyn Error>> {
    let device = match device_id {
        Some(uid) => device_with_uid(uid).ok_or_else(|| tr!("el micrófono no está conectado", "the microphone is not connected").to_owned())?,
        None => default_input().ok_or_else(|| tr!("no hay ningún micrófono", "there is no microphone").to_owned())?,
    };
    let uid = string_property(device, kAudioDevicePropertyDeviceUID).ok_or("no device id")?;
    let channels = input_channels(device).clamp(1, CHANNELS as u32);
    let mut format = AudioStreamBasicDescription {
        mSampleRate: SAMPLE_RATE as f64,
        mFormatID: kAudioFormatLinearPCM,
        mFormatFlags: kAudioFormatFlagIsFloat | kAudioFormatFlagIsPacked,
        mBytesPerPacket: channels * 4,
        mFramesPerPacket: 1,
        mBytesPerFrame: channels * 4,
        mChannelsPerFrame: channels,
        mBitsPerChannel: 32,
        mReserved: 0,
    };
    let mic = Mic { shared, channels: channels as usize, last: AtomicU64::new(0), start: Instant::now() };
    let mut queue: AudioQueueRef = std::ptr::null_mut();
    // Callbacks come on a thread of the queue's own (no run loop given).
    let status = unsafe {
        AudioQueueNewInput(NonNull::from(&mut format), Some(recorded), (&raw const mic).cast_mut().cast(), None, None, 0, NonNull::from(&mut queue))
    };
    if status != 0 || queue.is_null() {
        return Err(format!("{} ({status})", tr!("no se pudo abrir el micrófono", "could not open the microphone")).into());
    }
    let replaced = |quiet: bool| match device_id {
        // Asks every device for its name: only while it sends nothing.
        Some(uid) => quiet && device_with_uid(uid) != Some(device),
        None => default_input().map_or(quiet, |default| default != device),
    };
    let result = run_queue(queue, &uid, channels, &mic, replaced);
    unsafe {
        AudioQueueStop(queue, true);
        AudioQueueDispose(queue, true);
    }
    result
}

fn run_queue(queue: AudioQueueRef, uid: &str, channels: u32, mic: &Mic, replaced: impl Fn(bool) -> bool) -> Result<(), Box<dyn Error>> {
    let uid = CFString::from_str(uid);
    let mut uid_ref: *const CFString = &*uid;
    let status = unsafe {
        AudioQueueSetProperty(queue, kAudioQueueProperty_CurrentDevice, NonNull::from(&mut uid_ref).cast(), size_of::<*const CFString>() as u32)
    };
    if status != 0 {
        return Err(format!("{} ({status})", tr!("no se pudo abrir el micrófono", "could not open the microphone")).into());
    }
    // Blocks of 10 ms, three in turn.
    let bytes = SAMPLE_RATE / 100 * channels * 4;
    for _ in 0..3 {
        let mut buffer: AudioQueueBufferRef = std::ptr::null_mut();
        if unsafe { AudioQueueAllocateBuffer(queue, bytes, NonNull::from(&mut buffer)) } != 0 || buffer.is_null() {
            return Err("could not allocate audio buffers".into());
        }
        unsafe { AudioQueueEnqueueBuffer(queue, buffer, 0, std::ptr::null()) };
    }
    let status = unsafe { AudioQueueStart(queue, std::ptr::null()) };
    if status != 0 {
        return Err(format!("{} ({status})", tr!("no se pudo abrir el micrófono", "could not open the microphone")).into());
    }
    mic.shared.opened();
    let mut checked = Instant::now();
    while !mic.shared.stopped() {
        std::thread::sleep(Duration::from_millis(50));
        let quiet = quiet_for(mic.start, &mic.last);
        if quiet > SILENT_AFTER {
            mic.shared.silent();
        }
        if checked.elapsed() > CHECK_EVERY {
            checked = Instant::now();
            if replaced(quiet > CHECK_EVERY) {
                break;
            }
        }
    }
    Ok(())
}

/// How long since the last block arrived, `last` being when it did in ms since `start`. `last`
/// is read first: a block arriving between the two reads cannot make it later than now.
fn quiet_for(start: Instant, last: &AtomicU64) -> Duration {
    let last = last.load(Ordering::Acquire);
    Duration::from_millis((start.elapsed().as_millis() as u64).saturating_sub(last))
}

/// The planar or interleaved float samples of an audio sample buffer, as interleaved stereo.
fn stereo_samples(sample: &CMSampleBuffer) -> Option<Vec<f32>> {
    #[repr(C)]
    struct TwoBuffers {
        count: u32,
        buffers: [AudioBuffer; 2],
    }
    let empty = AudioBuffer { mNumberChannels: 0, mDataByteSize: 0, mData: std::ptr::null_mut() };
    let mut list = TwoBuffers { count: 0, buffers: [empty, empty] };
    let mut block: *mut CMBlockBuffer = std::ptr::null_mut();
    let status = unsafe {
        sample.audio_buffer_list_with_retained_block_buffer(
            std::ptr::null_mut(),
            (&raw mut list).cast::<AudioBufferList>(),
            size_of::<TwoBuffers>(),
            None,
            None,
            1, // kCMSampleBufferFlag_AudioBufferList_Assure16ByteAlignment
            &mut block,
        )
    };
    // Releases the block buffer that holds the samples once they are copied.
    let _block = NonNull::new(block).map(|b| unsafe { CFRetained::from_raw(b) });
    if status != 0 || list.count == 0 {
        return None;
    }
    let read = |b: &AudioBuffer| -> &[f32] {
        if b.mData.is_null() { &[] } else { unsafe { std::slice::from_raw_parts(b.mData as *const f32, b.mDataByteSize as usize / 4) } }
    };
    Some(match (list.count, list.buffers[0].mNumberChannels) {
        // Planar: one buffer a channel.
        (2, _) => read(&list.buffers[0]).iter().zip(read(&list.buffers[1])).flat_map(|(&l, &r)| [l, r]).collect(),
        (_, 2) => read(&list.buffers[0]).to_vec(),
        _ => read(&list.buffers[0]).iter().flat_map(|&s| [s, s]).collect(),
    })
}

/// Desktop audio through ScreenCaptureKit, which captures it by display: the main display's,
/// as a picture too small to cost anything.
fn desktop(kind: InputKind, shared: &InputShared) -> Result<(), Box<dyn Error>> {
    // An application without a window on screen plays on.
    let content = sck::content(false, || shared.stopped())?;
    let display = unsafe { content.0.displays() }.firstObject().ok_or_else(|| tr!("no hay ninguna pantalla", "there is no display").to_owned())?;
    let app = |pid: u32| unsafe { content.0.applications() }.iter().find(|a| unsafe { a.processID() } as u32 == pid);
    let filter = unsafe {
        match kind {
            InputKind::Application(pid) => {
                let app = app(pid).ok_or_else(|| tr!("la aplicación ya no está abierta", "the application is no longer open").to_owned())?;
                SCContentFilter::initWithDisplay_includingApplications_exceptingWindows(
                    SCContentFilter::alloc(),
                    &display,
                    &NSArray::from_retained_slice(&[app]),
                    &NSArray::new(),
                )
            }
            InputKind::SystemExcept(pid) => {
                let apps = app(pid).map_or_else(NSArray::new, |a| NSArray::from_retained_slice(&[a]));
                SCContentFilter::initWithDisplay_excludingApplications_exceptingWindows(SCContentFilter::alloc(), &display, &apps, &NSArray::new())
            }
            _ => SCContentFilter::initWithDisplay_excludingWindows(SCContentFilter::alloc(), &display, &NSArray::new()),
        }
    };
    let config = unsafe { SCStreamConfiguration::new() };
    unsafe {
        config.setCapturesAudio(true);
        config.setExcludesCurrentProcessAudio(true);
        config.setSampleRate(SAMPLE_RATE as isize);
        config.setChannelCount(CHANNELS as isize);
        config.setWidth(2);
        config.setHeight(2);
        config.setMinimumFrameInterval(CMTime { value: 1, timescale: 1, flags: CMTimeFlags::Valid, epoch: 0 });
    }
    let start = Instant::now();
    let last = Arc::new(AtomicU64::new(0));
    let stopped: Arc<Mutex<Option<(String, bool)>>> = Arc::default();
    // The samples go to the input from ScreenCaptureKit's queue, while this thread waits.
    let (tx, rx) = std::sync::mpsc::sync_channel::<Vec<f32>>(64);
    let on_sample = {
        let last = last.clone();
        move |sample: &CMSampleBuffer, kind: SCStreamOutputType| {
            if kind != SCStreamOutputType::Audio {
                return;
            }
            if let Some(samples) = stereo_samples(sample).filter(|s| !s.is_empty()) {
                last.store(start.elapsed().as_millis() as u64, Ordering::Release);
                let _ = tx.try_send(samples);
            }
        }
    };
    let on_stop = {
        let stopped = stopped.clone();
        move |why: String, by_user: bool| *stopped.lock().unwrap() = Some((why, by_user))
    };
    // The picture is asked for too: a stream with no output for it complains at every frame.
    let stream = sck::Stream::start(&filter, &config, &[SCStreamOutputType::Screen, SCStreamOutputType::Audio], on_sample, on_stop, || !shared.stopped())?;
    shared.opened();
    while !shared.stopped() {
        if let Some((why, by_user)) = stopped.lock().unwrap().take() {
            // Not an error when the user stopped it: it must not be started again.
            return if by_user { Ok(()) } else { Err(why.into()) };
        }
        match rx.recv_timeout(Duration::from_millis(50)) {
            Ok(samples) => shared.deliver(samples),
            Err(_) if quiet_for(start, &last) > SILENT_AFTER => shared.silent(),
            Err(_) => {}
        }
    }
    drop(stream);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn microphones_have_names_and_ids() {
        // Machines without a microphone (CI) list none; those that have one list it named.
        for device in list_devices(InputKind::Microphone) {
            assert!(!device.id.is_empty() && !device.name.is_empty(), "{device:?}");
        }
        assert!(list_devices(InputKind::System).is_empty());
    }

    #[test]
    fn a_block_newer_than_now_counts_as_no_quiet() {
        // A block stored between reading the clock and reading `last` must not underflow.
        let start = Instant::now();
        let last = AtomicU64::new(60_000);
        assert_eq!(quiet_for(start, &last), Duration::ZERO);
        last.store(0, Ordering::Release);
        std::thread::sleep(Duration::from_millis(5));
        assert!(quiet_for(start, &last) >= Duration::from_millis(5));
    }
}
