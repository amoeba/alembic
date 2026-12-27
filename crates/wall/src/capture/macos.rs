//! Captures the clients' windows with ScreenCaptureKit, which works while they're
//! behind other windows. The frames stay on the GPU.

mod title_bar;

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;

use block2::RcBlock;
use dispatch2::DispatchQueue;
use futures::channel::mpsc::UnboundedSender;
use objc2::rc::{Retained, autoreleasepool};
use objc2::runtime::ProtocolObject;
use objc2::{AllocAnyThread, DefinedClass, define_class, msg_send};
use objc2_core_foundation::{CFRetained, CGPoint, CGRect, CGSize};
use objc2_core_media::{CMClock, CMSampleBuffer, CMTime};
use objc2_core_video::{CVPixelBuffer, kCVPixelFormatType_420YpCbCr8BiPlanarFullRange};
use objc2_foundation::{NSError, NSObject, NSObjectProtocol};
use objc2_screen_capture_kit::{
    SCContentFilter, SCShareableContent, SCStream, SCStreamConfiguration, SCStreamDelegate,
    SCStreamErrorCode, SCStreamOutput, SCStreamOutputType, SCWindow,
};

use crate::Event;

/// How often to look for new, closed and resized windows.
const SCAN_INTERVAL: Duration = Duration::from_secs(1);
/// Tiles show the wall at this rate. Idle clients draw at most 10 frames a second.
const TILE_FPS: i32 = 10;

#[derive(Clone)]
pub struct Frame {
    pub buffer: CFRetained<CVPixelBuffer>,
    /// When the window was drawn, in seconds on the host clock.
    pub time: f64,
}

// SAFETY: CoreVideo buffers can be retained and released from any thread, and
// nothing writes to this one once ScreenCaptureKit has delivered it.
unsafe impl Send for Frame {}

pub struct Captured {
    pub frame: Option<Frame>,
    /// Size of the client area, in the client's own pixels.
    pub size: (f64, f64),
}

/// The latest frame of each client, by Windows PID.
pub type Frames = Arc<Mutex<HashMap<u32, Captured>>>;

/// Seconds on the clock that `Frame::time` uses.
pub fn now() -> f64 {
    unsafe { CMClock::host_time_clock().time().seconds() }
}

/// When a client's latest frame was drawn, in `now()` seconds, if there is one.
pub fn frame_time(frames: &Frames, pid: u32) -> Option<f64> {
    let frames = frames.lock().unwrap();
    Some(frames.get(&pid)?.frame.as_ref()?.time)
}

/// Whether a stream is still going, set from ScreenCaptureKit's threads.
#[derive(Clone, Default)]
struct Health(Arc<AtomicU8>);

impl Health {
    const FAILED: u8 = 1;
    /// The user stopped it, from the menu bar.
    const STOPPED: u8 = 2;

    fn fail(&self, error: &NSError) {
        let stopped = error.code() == SCStreamErrorCode::UserStopped.0;
        let health = if stopped { Self::STOPPED } else { Self::FAILED };
        self.0.store(health, Ordering::Relaxed);
    }

    /// Whether to start over. Only playing the client overrules the user.
    fn retry(&self, playing: bool) -> bool {
        match self.0.load(Ordering::Relaxed) {
            Self::FAILED => true,
            Self::STOPPED => playing,
            _ => false,
        }
    }
}

struct OutputState {
    health: Health,
    pid: u32,
    frames: Frames,
    events: UnboundedSender<Event>,
}

define_class!(
    // SAFETY: NSObject has no subclassing requirements.
    #[unsafe(super(NSObject))]
    #[name = "AlembicWallStreamOutput"]
    #[ivars = OutputState]
    struct Output;

    unsafe impl NSObjectProtocol for Output {}

    unsafe impl SCStreamOutput for Output {
        #[unsafe(method(stream:didOutputSampleBuffer:ofType:))]
        fn did_output(&self, _: &SCStream, sample: &CMSampleBuffer, _: SCStreamOutputType) {
            // Samples without an image say that nothing changed.
            let Some(buffer) = (unsafe { sample.image_buffer() }) else {
                return;
            };
            let state = self.ivars();
            let time = unsafe { sample.presentation_time_stamp().seconds() };
            if let Some(captured) = state.frames.lock().unwrap().get_mut(&state.pid) {
                captured.frame = Some(Frame { buffer, time });
            }
            let _ = state.events.unbounded_send(Event::Frame);
        }
    }

    unsafe impl SCStreamDelegate for Output {
        #[unsafe(method(stream:didStopWithError:))]
        fn did_stop(&self, _: &SCStream, error: &NSError) {
            // Not shown to the user, because this happens whenever a client closes. If
            // it's anything worse, starting again will fail too.
            eprintln!("Capture stopped: {}", error.localizedDescription());
            self.ivars().health.fail(error);
        }
    }
);

struct Capture {
    window: u32,
    /// How much of the top of the window to leave out.
    title_bar: f64,
    stream: Retained<SCStream>,
    output: Retained<Output>,
    health: Health,
    /// Client area size and whether it's being played: what the configuration depends on.
    configured: ((f64, f64), bool),
    /// Set if ScreenCaptureKit refused that, to try again.
    refused: Arc<AtomicBool>,
}

impl Capture {
    fn stop(self) {
        // Stopping takes a while, and frames can still arrive until it's done. The
        // stream doesn't keep its output alive, so we have to.
        let keep = (self.stream.clone(), self.output);
        let done = RcBlock::new(move |_: *mut NSError| {
            let _ = &keep;
        });
        unsafe { self.stream.stopCaptureWithCompletionHandler(Some(&done)) };
    }
}

/// Windows found by a scan. Only moves between ScreenCaptureKit's thread and ours.
struct Found(Vec<(u32, Retained<SCWindow>)>);
// SAFETY: SCWindow is an immutable snapshot.
unsafe impl Send for Found {}

/// Start capturing every client window. Send the PID being played, or None for the
/// wall, to the returned channel. `title_bar` is the height of ours, for windows whose own
/// we can't work out.
pub fn start(
    title_bar: f64,
    frames: Frames,
    events: UnboundedSender<Event>,
) -> mpsc::Sender<Option<u32>> {
    let (sender, playing_changes) = mpsc::channel();
    std::thread::spawn(move || {
        let mut captures: HashMap<u32, Capture> = HashMap::new();
        let mut playing = None;
        let mut failed: Option<String> = None;
        loop {
            // This thread has no pool of its own, so anything autoreleased would pile up.
            autoreleasepool(|_| match find_windows() {
                Ok(found) => {
                    if let Some(error) = failed.take() {
                        let _ = events.unbounded_send(Event::Recovered(error));
                    }
                    let gone = captures.extract_if(|pid, capture| {
                        let open = found
                            .iter()
                            .any(|(p, w)| p == pid && unsafe { w.windowID() } == capture.window);
                        // Ones that failed get opened again below.
                        !open || capture.health.retry(playing == Some(*pid))
                    });
                    for (pid, capture) in gone {
                        capture.stop();
                        frames.lock().unwrap().remove(&pid);
                    }
                    for (pid, window) in found {
                        let title_bar = captures.get(&pid).map_or_else(
                            || title_bar::height(&window).unwrap_or(title_bar),
                            |capture| capture.title_bar,
                        );
                        let frame = unsafe { window.frame() };
                        let size = (frame.size.width, frame.size.height - title_bar);
                        if size.0 < 1.0 || size.1 < 1.0 {
                            continue;
                        }
                        frames
                            .lock()
                            .unwrap()
                            .entry(pid)
                            .or_insert(Captured { frame: None, size })
                            .size = size;
                        let wanted = (size, playing == Some(pid));
                        if let Some(capture) = captures.get_mut(&pid) {
                            configure(capture, wanted);
                        } else if let Some(capture) =
                            open(pid, &window, title_bar, wanted, &frames, &events)
                        {
                            captures.insert(pid, capture);
                        }
                    }
                }
                Err(error) => {
                    // This is tried every second, so only say so once.
                    if failed.as_ref() != Some(&error) {
                        failed = Some(error.clone());
                        let _ = events.unbounded_send(Event::Failed(error));
                    }
                }
            });

            // Switch the played client's stream straight away, without a scan.
            match playing_changes.recv_timeout(SCAN_INTERVAL) {
                Ok(new) => {
                    // Skip to the latest, if there have been several.
                    playing = playing_changes.try_iter().last().unwrap_or(new);
                    autoreleasepool(|_| {
                        for (pid, capture) in &mut captures {
                            let wanted = (capture.configured.0, playing == Some(*pid));
                            configure(capture, wanted);
                        }
                    });
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => return,
            }
        }
    });
    sender
}

/// Client windows by Windows PID, which cork's relay puts in their titles.
fn find_windows() -> Result<Vec<(u32, Retained<SCWindow>)>, String> {
    let (sender, receiver) = mpsc::channel();
    let handler = RcBlock::new(
        move |content: *mut SCShareableContent, error: *mut NSError| {
            let found = match unsafe { content.as_ref() } {
                Some(content) => {
                    let windows = unsafe { content.windows() };
                    let clients = windows.iter().filter_map(|window| {
                        let title = unsafe { window.title() }?.to_string();
                        let pid = title.strip_prefix("Asheron's Call #")?.parse().ok()?;
                        Some((pid, window))
                    });
                    Ok(Found(clients.collect()))
                }
                None => Err(match unsafe { error.as_ref() } {
                    Some(error) => error.localizedDescription().to_string(),
                    None => "Failed to list windows".into(),
                }),
            };
            let _ = sender.send(found);
        },
    );
    unsafe {
        SCShareableContent::getShareableContentExcludingDesktopWindows_onScreenWindowsOnly_completionHandler(
            true, false, &handler,
        )
    };
    match receiver.recv_timeout(Duration::from_secs(10)) {
        Ok(found) => found.map(|found| found.0),
        Err(_) => Err("Timed out listing windows".into()),
    }
}

fn configuration(
    title_bar: f64,
    (size, playing): ((f64, f64), bool),
) -> Retained<SCStreamConfiguration> {
    let (width, height) = super::output_size(size, playing);
    let fps = if playing { super::MAX_FPS } else { TILE_FPS };
    unsafe {
        let configuration = SCStreamConfiguration::new();
        configuration.setPixelFormat(kCVPixelFormatType_420YpCbCr8BiPlanarFullRange);
        configuration.setSourceRect(CGRect::new(
            CGPoint::new(0.0, title_bar),
            CGSize::new(size.0, size.1),
        ));
        configuration.setWidth(width);
        configuration.setHeight(height);
        configuration.setMinimumFrameInterval(CMTime::new(1, fps));
        configuration.setShowsCursor(false);
        // We keep the latest frame, gpui can be drawing three more, and
        // ScreenCaptureKit needs some to fill. More would only use memory.
        configuration.setQueueDepth(6);
        configuration
    }
}

fn configure(capture: &mut Capture, wanted: ((f64, f64), bool)) {
    if capture.refused.swap(false, Ordering::Relaxed) || capture.configured != wanted {
        capture.configured = wanted;
        let configuration = configuration(capture.title_bar, wanted);
        let refused = capture.refused.clone();
        let done = RcBlock::new(move |error: *mut NSError| {
            if let Some(error) = unsafe { error.as_ref() } {
                eprintln!("Capture wasn't updated: {}", error.localizedDescription());
                refused.store(true, Ordering::Relaxed);
            }
        });
        unsafe {
            capture
                .stream
                .updateConfiguration_completionHandler(&configuration, Some(&done))
        };
    }
}

fn open(
    pid: u32,
    window: &SCWindow,
    title_bar: f64,
    wanted: ((f64, f64), bool),
    frames: &Frames,
    events: &UnboundedSender<Event>,
) -> Option<Capture> {
    let health = Health::default();
    let output = Output::alloc().set_ivars(OutputState {
        health: health.clone(),
        pid,
        frames: frames.clone(),
        events: events.clone(),
    });
    let output: Retained<Output> = unsafe { msg_send![super(output), init] };
    unsafe {
        let filter =
            SCContentFilter::initWithDesktopIndependentWindow(SCContentFilter::alloc(), window);
        let stream = SCStream::initWithFilter_configuration_delegate(
            SCStream::alloc(),
            &filter,
            &configuration(title_bar, wanted),
            Some(ProtocolObject::from_ref(&*output)),
        );
        let queue = DispatchQueue::new("alembic.wall.capture", None);
        if let Err(error) = stream.addStreamOutput_type_sampleHandlerQueue_error(
            ProtocolObject::from_ref(&*output),
            SCStreamOutputType::Screen,
            Some(&queue),
        ) {
            let _ = events.unbounded_send(Event::Failed(error.localizedDescription().to_string()));
            return None;
        }
        let (events, failed) = (events.clone(), health.clone());
        stream.startCaptureWithCompletionHandler(Some(&RcBlock::new(
            move |error: *mut NSError| {
                if let Some(error) = error.as_ref() {
                    failed.fail(error);
                    let _ = events
                        .unbounded_send(Event::Failed(error.localizedDescription().to_string()));
                }
            },
        )));
        Some(Capture {
            window: window.windowID(),
            title_bar,
            stream,
            output,
            health,
            configured: wanted,
            refused: Default::default(),
        })
    }
}

/// The element that paints a client's latest captured frame, or `None` for a
/// blank tile. Called from the UI's paint; clones the current `CVPixelBuffer`
/// (cheap, it's refcounted) and hands it to gpui's `surface()` element.
pub fn tile_child(frames: &Frames, pid: u32) -> Option<gpui::AnyElement> {
    use gpui::prelude::*;
    let frame = frames
        .lock()
        .unwrap()
        .get(&pid)
        .and_then(|c| c.frame.clone())?;
    Some(
        gpui::surface(frame.buffer)
            .object_fit(gpui::ObjectFit::Fill)
            .size_full()
            .into_any_element(),
    )
}
