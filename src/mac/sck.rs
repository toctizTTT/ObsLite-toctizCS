//! ScreenCaptureKit, shared by screen capture (`capture`) and desktop audio (`audio`): the
//! displays, windows and applications that can be captured, and a running stream that hands
//! its samples to a closure.

use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use block2::RcBlock;
use objc2::rc::Retained;
use objc2::runtime::ProtocolObject;
use objc2::{AllocAnyThread, DefinedClass, define_class, msg_send};
use objc2_core_media::CMSampleBuffer;
use objc2_foundation::{NSError, NSObject, NSObjectProtocol};
use objc2_screen_capture_kit::{
    SCContentFilter, SCShareableContent, SCStream, SCStreamConfiguration, SCStreamDelegate, SCStreamOutput, SCStreamOutputType,
};

use crate::i18n::tr;

/// How long ScreenCaptureKit is waited for when asked something.
const ANSWER_WAIT: Duration = Duration::from_secs(10);
/// The same when it is asked to stop.
const STOP_WAIT: Duration = Duration::from_secs(2);

/// An Objective-C object handed between threads; only the kinds that are safe to (`ThreadSafe`).
pub struct Shared<T: ThreadSafe>(pub Retained<T>);
unsafe impl<T: ThreadSafe> Send for Shared<T> {}
unsafe impl<T: ThreadSafe> Sync for Shared<T> {}

/// Objective-C classes whose objects may be used and released from any thread.
///
/// # Safety
/// Only for classes that are immutable once made or documented as safe to call from any thread.
pub unsafe trait ThreadSafe {}
// Immutable once ScreenCaptureKit hands them over.
unsafe impl ThreadSafe for SCShareableContent {}
unsafe impl ThreadSafe for SCContentFilter {}
// Started and stopped from any thread; it calls back on queues of its own.
unsafe impl ThreadSafe for SCStream {}
// Its only state is its handlers, which are Send and Sync.
unsafe impl ThreadSafe for Output {}

/// Why ScreenCaptureKit failed, for the user: it usually means the permission is missing.
fn error_text(error: &NSError) -> String {
    let text = error.localizedDescription().to_string();
    // -3801: the user declined (or has not yet granted) Screen Recording.
    if error.code() == -3801 {
        return tr!(
            "Obs Lite necesita permiso de Grabación de pantalla: actívalo en Ajustes del Sistema > Privacidad y seguridad, y vuelve a abrir Obs Lite",
            "Obs Lite needs the Screen Recording permission: turn it on in System Settings > Privacy & Security, then open Obs Lite again"
        )
        .to_owned();
    }
    text
}

/// What can be captured now: displays, windows (only those `on_screen`, or all) and their
/// applications. The first time, macOS asks the user for the Screen Recording permission. The wait
/// ends early once `stopped` says the answer is no longer wanted: the window waits for the threads
/// it stops.
pub fn content(on_screen: bool, stopped: impl Fn() -> bool) -> Result<Shared<SCShareableContent>, String> {
    let (tx, rx) = mpsc::channel();
    let tx = Mutex::new(Some(tx));
    let block = RcBlock::new(move |content: *mut SCShareableContent, error: *mut NSError| {
        let answer = match (unsafe { Retained::retain(content) }, unsafe { error.as_ref() }) {
            (Some(content), _) => Ok(Shared(content)),
            (None, Some(error)) => Err(error_text(error)),
            (None, None) => Err("ScreenCaptureKit".to_owned()),
        };
        if let Some(tx) = tx.lock().unwrap().take() {
            let _ = tx.send(answer);
        }
    });
    unsafe { SCShareableContent::getShareableContentExcludingDesktopWindows_onScreenWindowsOnly_completionHandler(true, on_screen, &block) };
    answer(&rx, stopped)
}

/// Runs a ScreenCaptureKit call that answers with an optional error. Waited for as `content` is.
fn call(stopped: impl Fn() -> bool, start: impl FnOnce(&block2::DynBlock<dyn Fn(*mut NSError)>)) -> Result<(), String> {
    answer(&ask(start), stopped)
}

/// Where a ScreenCaptureKit call that answers with an optional error will answer.
fn ask(start: impl FnOnce(&block2::DynBlock<dyn Fn(*mut NSError)>)) -> mpsc::Receiver<Result<(), String>> {
    let (tx, rx) = mpsc::channel();
    let tx = Mutex::new(Some(tx));
    let block = RcBlock::new(move |error: *mut NSError| {
        let answer = unsafe { error.as_ref() }.map_or(Ok(()), |e| Err(error_text(e)));
        if let Some(tx) = tx.lock().unwrap().take() {
            let _ = tx.send(answer);
        }
    });
    start(&block);
    rx
}

/// What macOS answers on `rx`, or an error if it takes too long or `stopped` says it is no longer
/// wanted.
fn answer<T>(rx: &mpsc::Receiver<Result<T, String>>, stopped: impl Fn() -> bool) -> Result<T, String> {
    let asked = Instant::now();
    loop {
        match rx.recv_timeout(Duration::from_millis(100)) {
            Ok(answer) => return answer,
            Err(mpsc::RecvTimeoutError::Timeout) if asked.elapsed() < ANSWER_WAIT && !stopped() => {}
            Err(_) => return Err(tr!("ScreenCaptureKit no respondió", "ScreenCaptureKit did not answer").to_owned()),
        }
    }
}

/// `SCStreamErrorUserStopped`: *Stop Sharing* in macOS' own menu.
const USER_STOPPED: isize = -3817;

type OnSample = Box<dyn Fn(&CMSampleBuffer, SCStreamOutputType) + Send + Sync>;
type OnStop = Box<dyn Fn(String, bool) + Send + Sync>;

pub struct Handlers {
    on_sample: OnSample,
    on_stop: OnStop,
}

define_class!(
    /// Receives a stream's samples and hears when it stops.
    #[unsafe(super(NSObject))]
    #[name = "ObsLiteStreamOutput"]
    #[ivars = Handlers]
    struct Output;

    unsafe impl NSObjectProtocol for Output {}

    unsafe impl SCStreamOutput for Output {
        #[unsafe(method(stream:didOutputSampleBuffer:ofType:))]
        fn did_output(&self, _stream: &SCStream, sample: &CMSampleBuffer, kind: SCStreamOutputType) {
            (self.ivars().on_sample)(sample, kind);
        }
    }

    unsafe impl SCStreamDelegate for Output {
        #[unsafe(method(stream:didStopWithError:))]
        fn did_stop(&self, _stream: &SCStream, error: &NSError) {
            (self.ivars().on_stop)(error_text(error), error.code() == USER_STOPPED);
        }
    }
);

impl Output {
    fn new(handlers: Handlers) -> Retained<Self> {
        let this = Self::alloc().set_ivars(handlers);
        unsafe { msg_send![super(this), init] }
    }
}

/// A running capture stream; dropping it stops it.
pub struct Stream {
    stream: Shared<SCStream>,
    _output: Shared<Output>,
    stopped: Arc<std::sync::atomic::AtomicBool>,
}

impl Stream {
    /// Starts capturing what `filter` shows, as `config` says, with samples of the `kinds` going
    /// to `on_sample` (on a queue of ScreenCaptureKit's) and why it stopped by itself (a window
    /// closed, the permission taken back) to `on_stop`, with whether the user stopped it. macOS is
    /// not waited for any longer once `wanted` says no.
    pub fn start(
        filter: &SCContentFilter,
        config: &SCStreamConfiguration,
        kinds: &[SCStreamOutputType],
        on_sample: impl Fn(&CMSampleBuffer, SCStreamOutputType) + Send + Sync + 'static,
        on_stop: impl Fn(String, bool) + Send + Sync + 'static,
        wanted: impl Fn() -> bool,
    ) -> Result<Self, String> {
        let stopped = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let on_stop = {
            let stopped = stopped.clone();
            move |why: String, by_user: bool| {
                stopped.store(true, std::sync::atomic::Ordering::Release);
                on_stop(why, by_user);
            }
        };
        let output = Output::new(Handlers { on_sample: Box::new(on_sample), on_stop: Box::new(on_stop) });
        let delegate = ProtocolObject::<dyn SCStreamDelegate>::from_ref(&*output);
        let stream = unsafe { SCStream::initWithFilter_configuration_delegate(SCStream::alloc(), filter, config, Some(delegate)) };
        let receiver = ProtocolObject::<dyn SCStreamOutput>::from_ref(&*output);
        for kind in kinds {
            unsafe { stream.addStreamOutput_type_sampleHandlerQueue_error(receiver, *kind, None) }.map_err(|e| error_text(&e))?;
        }
        let started = ask(|done| unsafe { stream.startCaptureWithCompletionHandler(Some(done)) });
        let this = Self { stream: Shared(stream), _output: Shared(output), stopped };
        if let Err(e) = answer(&started, || !wanted()) {
            // One given up on would capture once macOS gets to it: stopped then, not before, when
            // there is nothing to stop yet.
            std::thread::spawn(move || {
                let _ = started.recv();
                drop(this);
            });
            return Err(e);
        }
        Ok(this)
    }

    /// Goes on capturing as `config` says, not waiting any longer once `stopped`.
    pub fn update(&self, config: &SCStreamConfiguration, stopped: impl Fn() -> bool) -> Result<(), String> {
        call(stopped, |done| unsafe { self.stream.0.updateConfiguration_completionHandler(config, Some(done)) })
    }
}

impl Drop for Stream {
    fn drop(&mut self) {
        if !self.stopped.load(std::sync::atomic::Ordering::Acquire) {
            // The window may be waiting for this one: asked all the same, but not waited for long.
            let asked = Instant::now();
            let _ = call(|| asked.elapsed() > STOP_WAIT, |done| unsafe { self.stream.0.stopCaptureWithCompletionHandler(Some(done)) });
        }
    }
}
