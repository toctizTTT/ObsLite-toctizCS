//! Audio capture through WASAPI, in shared mode with automatic conversion to 48 kHz stereo f32.

use std::collections::VecDeque;
use std::error::Error;
use std::thread;
use std::time::{Duration, Instant};

use wasapi::{AudioClient, DeviceEnumerator, Direction, SampleType, StreamMode, WaveFormat};
use windows::Win32::Foundation::E_ACCESSDENIED;
use windows::core::HRESULT;

use crate::audio::{CHANNELS, Device, InputKind, InputShared, SAMPLE_RATE};
use crate::i18n::tr;

fn direction(kind: InputKind) -> Direction {
    match kind {
        // Loopback capture opens the render (output) endpoint.
        InputKind::System | InputKind::SystemExcept(_) | InputKind::Application(_) => Direction::Render,
        InputKind::Microphone => Direction::Capture,
    }
}

/// Active endpoints for an input kind. One that cannot be read (unplugged just now, or a driver
/// that gives no name) is left out, without hiding the others.
pub fn list_devices(kind: InputKind) -> Vec<Device> {
    let list = move || -> Result<Vec<Device>, Box<dyn Error>> {
        wasapi::initialize_mta().ok()?;
        let collection = DeviceEnumerator::new()?.get_device_collection(direction(kind))?;
        let read = |device: wasapi::Device| Some(Device { id: device.get_id().ok()?, name: device.get_friendlyname().ok()? });
        Ok(collection.into_iter().flatten().filter_map(read).collect())
    };
    // COM is initialized per thread; keep it off the UI thread.
    thread::spawn(move || list().map_err(|e| e.to_string())).join().ok().and_then(Result::ok).unwrap_or_default()
}

/// Captures until asked to stop. An input on the default device follows it: when Windows
/// switches to another (headphones plugged in) or the one in use goes away, the new default is
/// opened. A chosen device that goes away, or a stream that never opened, ends with an error.
pub fn capture(kind: InputKind, device_id: Option<&str>, shared: &InputShared) -> Result<(), Box<dyn Error>> {
    wasapi::initialize_mta().ok()?;
    let follows_default = device_id.is_none() && matches!(kind, InputKind::System | InputKind::Microphone);
    let mut opened = false;
    while !shared.stopped() {
        let started = Instant::now();
        match stream(kind, device_id, shared, follows_default, &mut opened) {
            Ok(()) => {}
            Err(_) if follows_default && opened => {
                shared.silent();
                // The device went away, or its format changed, while it was in use: the default one
                // may be ready already.
                if started.elapsed() >= Duration::from_secs(1) {
                    continue;
                }
                // No default device for now (the only one was unplugged): try again shortly, still
                // stopping at once when asked.
                for _ in 0..20 {
                    if shared.stopped() {
                        break;
                    }
                    thread::sleep(Duration::from_millis(50));
                }
            }
            Err(e) => return Err(explain(kind, e)),
        }
    }
    Ok(())
}

/// Says why a device could not be used, where the user can fix it.
fn explain(kind: InputKind, e: Box<dyn Error>) -> Box<dyn Error> {
    const AUDCLNT_E_DEVICE_INVALIDATED: HRESULT = HRESULT(0x88890004_u32 as i32);
    const AUDCLNT_E_DEVICE_IN_USE: HRESULT = HRESULT(0x8889000A_u32 as i32);
    let windows = match e.downcast_ref::<wasapi::WasapiError>() {
        Some(wasapi::WasapiError::Windows(w)) => Some(w),
        _ => e.downcast_ref::<windows::core::Error>(),
    };
    let Some(windows) = windows else { return e };
    let mut known = vec![
        (AUDCLNT_E_DEVICE_IN_USE, tr!("otra aplicación usa este dispositivo en modo exclusivo", "another app is using this device in exclusive mode")),
        (AUDCLNT_E_DEVICE_INVALIDATED, tr!("el dispositivo se desconectó o se desactivó", "the device was unplugged or turned off")),
    ];
    // Windows' privacy settings block microphones only.
    if kind == InputKind::Microphone {
        known.push((
            E_ACCESSDENIED,
            tr!(
                "Obs Lite no tiene acceso al micrófono: actívalo en Configuración > Privacidad y seguridad > Micrófono",
                "Obs Lite has no access to the microphone: turn it on in Settings > Privacy & security > Microphone"
            ),
        ));
    }
    super::sys::explain(windows, &known).into()
}

/// One stream, until asked to stop or, when following the default device, until that changes.
fn stream(kind: InputKind, device_id: Option<&str>, shared: &InputShared, follows_default: bool, opened: &mut bool) -> Result<(), Box<dyn Error>> {
    let format = WaveFormat::new(32, 32, SampleType::Float, SAMPLE_RATE as usize, CHANNELS, None);
    let enumerator = DeviceEnumerator::new()?;
    let mut device_in_use = None;
    let (mut client, mode) = match kind {
        // Process loopback (Windows 10 2004+) only works event-driven. It includes the process
        // tree, or excludes it and takes everything else that plays.
        InputKind::Application(pid) | InputKind::SystemExcept(pid) => (
            AudioClient::new_application_loopback_client(pid, matches!(kind, InputKind::Application(_)))?,
            StreamMode::EventsShared { autoconvert: true, buffer_duration_hns: 0 },
        ),
        _ => {
            let device = match device_id {
                Some(id) => enumerator.get_device(id)?,
                None => enumerator.get_default_device(direction(kind))?,
            };
            device_in_use = Some(device.get_id()?);
            // A microphone always sends packets (silence too), every 10 ms: woken when each one
            // is ready instead of looking every 5 ms. Desktop sound is still looked for: its
            // loopback sends nothing while nothing plays.
            let mode = if kind == InputKind::Microphone {
                StreamMode::EventsShared { autoconvert: true, buffer_duration_hns: 1_000_000 }
            } else {
                StreamMode::PollingShared { autoconvert: true, buffer_duration_hns: 1_000_000 }
            };
            (device.get_iaudioclient()?, mode)
        }
    };
    client.initialize_client(&format, Direction::Capture, mode, None)?;
    let event = match mode {
        StreamMode::EventsShared { .. } => Some(client.set_get_eventhandle()?),
        _ => None,
    };
    let capture = client.get_audiocaptureclient()?;
    client.start_stream()?;
    *opened = true;
    shared.opened();

    let mut raw: VecDeque<u8> = VecDeque::new();
    let mut raw_bytes: Vec<u8> = Vec::new();
    let mut samples: Vec<f32> = Vec::new();
    let mut checked = Instant::now();
    let mut last_sound = Instant::now();
    while !shared.stopped() {
        // Every packet waiting, not one per wake-up: otherwise a delay is never caught up.
        loop {
            let before = raw.len();
            let info = capture.read_from_device_to_deque(&mut raw)?;
            if raw.len() == before {
                break;
            }
            if info.flags.silent {
                raw.range_mut(before..).for_each(|b| *b = 0);
            }
        }
        let active = shared.is_active();
        let usable = raw.len() / 4 * 4;
        if usable > 0 {
            raw_bytes.clear();
            raw_bytes.extend(raw.drain(..usable));
            if active {
                samples.clear();
                samples.extend(raw_bytes.as_chunks::<4>().0.iter().map(|c| f32::from_le_bytes(*c)));
                shared.deliver_slice(&mut samples);
                last_sound = Instant::now();
            } else {
                shared.silent();
            }
        } else if !active || last_sound.elapsed() >= Duration::from_millis(50) {
            // Polled every 5 ms against 10 ms packets, half the polls find nothing: only a
            // longer wait is silence. Otherwise the meter dropped between packets and every
            // packet woke the window, about 100 times a second (as on Linux, after 50 ms).
            shared.silent();
        }
        let check_every = if active { Duration::from_secs(1) } else { Duration::from_secs(3) };
        if follows_default && checked.elapsed() >= check_every {
            checked = Instant::now();
            let default = enumerator.get_default_device(direction(kind)).and_then(|d| d.get_id());
            if default.ok() != device_in_use {
                break;
            }
        }
        match &event {
            // Times out while the application is silent; that is fine. A microphone's packet is
            // looked for after 10 ms at the latest, as the desktop's is in silence, in case its
            // driver does not signal.
            Some(event) => {
                let wait_ms = if !active { 50 } else if kind == InputKind::Microphone { 10 } else { 20 };
                let _ = event.wait_for_event(wait_ms);
            }
            // Wait gently when neither recorded nor displayed in the tray; match 10 ms WASAPI blocks closely when active.
            None => {
                let sleep_ms = if !active {
                    50
                } else if last_sound.elapsed() >= Duration::from_millis(50) {
                    10
                } else {
                    8
                };
                thread::sleep(Duration::from_millis(sleep_ms));
            }
        }
    }
    client.stop_stream()?;
    Ok(())
}
