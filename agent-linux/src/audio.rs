//! A window's sound on Linux, through the PulseAudio API (PulseAudio
//! itself, or PipeWire's pulse server): the window's process comes from
//! sway's tree, its playback streams (sink inputs) are found by their
//! `application.process.id` (the process or any it started, as a browser
//! plays from a child), and one of them is recorded through a monitor
//! stream of just that sink input: what the application plays, nothing
//! else. An application that is not playing yet is looked for again every
//! two seconds; 48 kHz stereo 16-bit, Pulse converting.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::time::{Duration, Instant};

use libpulse_binding as pulse;
use pulse::callbacks::ListResult;
use pulse::context::{Context, FlagSet as ContextFlags, State as ContextState};
use pulse::def::BufferAttr;
use pulse::mainloop::standard::{IterateResult, Mainloop};
use pulse::operation::State as OperationState;
use pulse::sample::{Format, Spec};
use pulse::stream::{FlagSet as StreamFlags, PeekResult, State as StreamState, Stream};
use windowcast_host::audio::AudioSource;
use windowcast_protocol::WindowId;

use crate::sway::Sway;
use crate::toplevels;

/// How often an application that is not playing is looked for again.
const RESCAN: Duration = Duration::from_secs(2);

/// The process ids of `pid` and every process it started, from /proc.
fn process_tree(pid: u32) -> HashSet<u32> {
    let mut children: HashMap<u32, Vec<u32>> = HashMap::new();
    if let Ok(entries) = std::fs::read_dir("/proc") {
        for entry in entries.flatten() {
            let Some(child) = entry
                .file_name()
                .to_str()
                .and_then(|n| n.parse::<u32>().ok())
            else {
                continue;
            };
            let Ok(stat) = std::fs::read_to_string(entry.path().join("stat")) else {
                continue;
            };
            // "pid (comm) state ppid ...": the command may hold spaces and
            // parentheses, so read after the last ')'.
            let Some(rest) = stat.rfind(')').map(|at| &stat[at + 1..]) else {
                continue;
            };
            if let Some(parent) = rest.split_whitespace().nth(1).and_then(|p| p.parse().ok()) {
                children.entry(parent).or_default().push(child);
            }
        }
    }
    let mut tree = HashSet::from([pid]);
    let mut queue = vec![pid];
    while let Some(next) = queue.pop() {
        for &child in children.get(&next).into_iter().flatten() {
            if tree.insert(child) {
                queue.push(child);
            }
        }
    }
    tree
}

/// The Pulse connection and the recording, made on the stream's thread
/// (the Pulse objects are not Send). Fields drop in order: stream,
/// context, then the main loop.
struct Recording {
    stream: Option<Stream>,
    context: Context,
    mainloop: Mainloop,
}

impl Recording {
    fn connect() -> Result<Self, String> {
        let mut mainloop = Mainloop::new().ok_or("no Pulse main loop")?;
        let mut context = Context::new(&mainloop, "windowcast").ok_or("no Pulse context")?;
        context
            .connect(None, ContextFlags::NOAUTOSPAWN, None)
            .map_err(|e| format!("no Pulse server: {e}"))?;
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            match context.get_state() {
                ContextState::Ready => break,
                ContextState::Failed | ContextState::Terminated => {
                    return Err("could not connect to the Pulse server".into())
                }
                _ => {}
            }
            if Instant::now() >= deadline {
                return Err("the Pulse server did not answer".into());
            }
            if let IterateResult::Err(e) = mainloop.iterate(false) {
                return Err(format!("Pulse: {e}"));
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        Ok(Recording {
            stream: None,
            context,
            mainloop,
        })
    }

    /// Runs the main loop for a bounded introspection operation.
    fn wait(&mut self, state: impl Fn() -> OperationState) -> Result<(), String> {
        self.wait_until(state, Instant::now() + Duration::from_secs(5))
    }

    fn wait_until(
        &mut self,
        state: impl Fn() -> OperationState,
        deadline: Instant,
    ) -> Result<(), String> {
        while state() == OperationState::Running {
            if Instant::now() >= deadline {
                return Err("Pulse introspection timed out".into());
            }
            if let IterateResult::Err(e) = self.mainloop.iterate(false) {
                return Err(format!("Pulse: {e}"));
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        Ok(())
    }

    /// Resolve the desktop playback sink's exact monitor source, never the default recording source.
    fn desktop_monitor(&mut self) -> Result<Monitor, String> {
        // The three introspection requests share one deadline; a stalled
        // server must not hold the capture thread across revocation indefinitely.
        let deadline = Instant::now() + Duration::from_millis(250);
        let name = Rc::new(RefCell::new(None::<String>));
        let into = name.clone();
        let op = self.context.introspect().get_server_info(move |info| {
            *into.borrow_mut() = info.default_sink_name.as_ref().map(ToString::to_string);
        });
        self.wait_until(|| op.get_state(), deadline)?;
        let name = name
            .borrow()
            .clone()
            .filter(|n| !n.is_empty() && n != "windowcast_microphone_sink")
            .ok_or("no eligible default playback sink")?;
        let monitor = Rc::new(RefCell::new(None::<Monitor>));
        let into = monitor.clone();
        let op = self
            .context
            .introspect()
            .get_sink_info_by_name(&name, move |item| {
                if let ListResult::Item(info) = item {
                    if let Some(source) = info.monitor_source_name.as_ref() {
                        *into.borrow_mut() = Some(Monitor {
                            sink: info.index,
                            source: info.monitor_source,
                            name: source.to_string(),
                        });
                    }
                }
            });
        self.wait_until(|| op.get_state(), deadline)?;
        let monitor = monitor
            .borrow()
            .clone()
            .filter(|m| !m.name.is_empty())
            .ok_or("playback sink has no monitor")?;
        let valid = Rc::new(RefCell::new(false));
        let into = valid.clone();
        let expected = monitor.clone();
        let op = self
            .context
            .introspect()
            .get_source_info_by_index(monitor.source, move |item| {
                if let ListResult::Item(info) = item {
                    *into.borrow_mut() = info.index == expected.source
                        && info.name.as_deref() == Some(expected.name.as_str())
                        && info.monitor_of_sink == Some(expected.sink);
                }
            });
        self.wait_until(|| op.get_state(), deadline)?;
        if !*valid.borrow() {
            return Err("the playback monitor identity could not be verified".into());
        }
        Ok(monitor)
    }

    /// A sink input played by one of `pids`, and its sink's monitor source.
    fn find(&mut self, pids: &HashSet<u32>) -> Result<Option<(u32, String)>, String> {
        let found: Rc<RefCell<Option<(u32, u32)>>> = Rc::default();
        let into = Rc::clone(&found);
        let pids = pids.clone();
        let operation = self
            .context
            .introspect()
            .get_sink_input_info_list(move |result| {
                if let ListResult::Item(info) = result {
                    let pid = info
                        .proplist
                        .get_str("application.process.id")
                        .and_then(|p| p.parse::<u32>().ok());
                    if pid.is_some_and(|pid| pids.contains(&pid)) && into.borrow().is_none() {
                        *into.borrow_mut() = Some((info.index, info.sink));
                    }
                }
            });
        self.wait(|| operation.get_state())?;
        let Some((input, sink)) = *found.borrow() else {
            return Ok(None);
        };
        let monitor: Rc<RefCell<Option<String>>> = Rc::default();
        let into = Rc::clone(&monitor);
        let operation = self
            .context
            .introspect()
            .get_sink_info_by_index(sink, move |result| {
                if let ListResult::Item(info) = result {
                    *into.borrow_mut() = info.monitor_source_name.as_ref().map(|n| n.to_string());
                }
            });
        self.wait(|| operation.get_state())?;
        let monitor = monitor.borrow().clone();
        Ok(monitor.map(|monitor| (input, monitor)))
    }

    /// Records sink input `input` through `monitor`.
    fn record(&mut self, input: Option<u32>, monitor: &str) -> Result<(), String> {
        let spec = Spec {
            format: Format::S16le,
            channels: 2,
            rate: 48_000,
        };
        let mut stream =
            Stream::new(&mut self.context, "window sound", &spec, None).ok_or("no Pulse stream")?;
        if let Some(input) = input {
            stream
                .set_monitor_stream(input)
                .map_err(|e| format!("monitor stream: {e}"))?;
        }
        // Fragments of 20 ms, for little delay.
        let attr = BufferAttr {
            maxlength: u32::MAX,
            tlength: u32::MAX,
            prebuf: u32::MAX,
            minreq: u32::MAX,
            fragsize: 3840,
        };
        stream
            .connect_record(
                Some(monitor),
                Some(&attr),
                StreamFlags::ADJUST_LATENCY | StreamFlags::DONT_MOVE,
            )
            .map_err(|e| format!("record: {e}"))?;
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            match stream.get_state() {
                StreamState::Ready => break,
                StreamState::Failed | StreamState::Terminated => {
                    return Err("the recording failed".into())
                }
                _ => {}
            }
            if Instant::now() >= deadline {
                return Err("the recording did not start".into());
            }
            if let IterateResult::Err(e) = self.mainloop.iterate(false) {
                return Err(format!("Pulse: {e}"));
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        self.stream = Some(stream);
        Ok(())
    }

    /// Up to `timeout` of the main loop, then whatever was recorded. `None`
    /// when the recording ended (the application stopped playing).
    fn read(&mut self, timeout: Duration) -> Result<Option<Vec<i16>>, String> {
        let deadline = Instant::now() + timeout;
        let mut samples = Vec::new();
        loop {
            let stream = self.stream.as_mut().expect("recording");
            match stream.get_state() {
                StreamState::Failed | StreamState::Terminated => return Ok(None),
                _ => {}
            }
            loop {
                match stream.peek().map_err(|e| format!("peek: {e}"))? {
                    PeekResult::Empty => break,
                    PeekResult::Hole(bytes) => {
                        push_hole_silence(&mut samples, bytes)?;
                        stream.discard().map_err(|e| format!("discard: {e}"))?;
                    }
                    PeekResult::Data(data) => {
                        samples.extend(
                            data.as_chunks::<2>()
                                .0
                                .iter()
                                .map(|pair| i16::from_le_bytes(*pair)),
                        );
                        stream.discard().map_err(|e| format!("discard: {e}"))?;
                    }
                }
            }
            if !samples.is_empty() || Instant::now() >= deadline {
                return Ok(Some(samples));
            }
            if let IterateResult::Err(e) = self.mainloop.iterate(false) {
                return Err(format!("Pulse: {e}"));
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }
}

/// Appends the silence for a Pulse hole of `bytes` (interleaved stereo S16LE,
/// 4 bytes a frame), so the sample stream keeps the hole's duration. A
/// trailing partial frame is dropped, never half-filled.
fn push_hole_silence(samples: &mut Vec<i16>, bytes: usize) -> Result<(), String> {
    let count = (bytes / 4) * 2;
    let total = samples
        .len()
        .checked_add(count)
        .ok_or("the audio hole is too large")?;
    samples
        .try_reserve(count)
        .map_err(|_| "no memory for the audio hole".to_string())?;
    samples.resize(total, 0);
    Ok(())
}

pub struct WindowAudio {
    pid: u32,
    recording: Option<Recording>,
    last_scan: Option<Instant>,
    /// The last problem reported, so a rescan does not repeat it.
    reported: Option<String>,
}

// The Pulse objects in `recording` are made on, and only used from, the
// stream's thread, after the move (open_audio hands this over empty).
unsafe impl Send for WindowAudio {}

impl WindowAudio {
    /// A window whose process is already known (KWin reports it).
    pub fn for_process(pid: u32) -> Self {
        WindowAudio {
            pid,
            recording: None,
            last_scan: None,
            reported: None,
        }
    }

    /// Finds `window`'s process (needs sway); the recording starts on the
    /// stream's thread.
    pub fn open(window: WindowId) -> Result<Self, String> {
        let mut sway = Sway::connect().ok_or("window sound needs sway (no $SWAYSOCK)")?;
        let placed = sway
            .windows()
            .map_err(|e| format!("sway: {e}"))?
            .into_iter()
            .find(|w| toplevels::window_id(&w.identifier) == window)
            .ok_or("sway does not know this window")?;
        let pid = placed
            .pid
            .ok_or("sway does not know the window's process")?;
        Ok(WindowAudio {
            pid,
            recording: None,
            last_scan: None,
            reported: None,
        })
    }

    /// Starts recording if the application is playing; false if not (yet).
    fn start(&mut self) -> Result<bool, String> {
        if self.last_scan.is_some_and(|at| at.elapsed() < RESCAN) {
            return Ok(false);
        }
        self.last_scan = Some(Instant::now());
        let mut recording = Recording::connect()?;
        let Some((input, monitor)) = recording.find(&process_tree(self.pid))? else {
            return Ok(false);
        };
        recording.record(Some(input), &monitor)?;
        self.recording = Some(recording);
        Ok(true)
    }
}

impl AudioSource for WindowAudio {
    fn next_samples(&mut self) -> Option<Vec<i16>> {
        if self.recording.is_none() {
            match self.start() {
                Ok(true) => {}
                Ok(false) => {
                    std::thread::sleep(Duration::from_millis(100));
                    return Some(Vec::new());
                }
                Err(e) => {
                    if self.reported.as_ref() != Some(&e) {
                        eprintln!("window sound: {e}");
                        self.reported = Some(e);
                    }
                    std::thread::sleep(Duration::from_millis(100));
                    return Some(Vec::new());
                }
            }
        }
        let recording = self.recording.as_mut().expect("recording");
        match recording.read(Duration::from_millis(100)) {
            Ok(Some(samples)) => Some(samples),
            // The application stopped playing: look for it again.
            Ok(None) | Err(_) => {
                self.recording = None;
                Some(Vec::new())
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Monitor {
    sink: u32,
    source: u32,
    name: String,
}

/// One seat's playback mix, requested only after the host admits explicit desktop consent.
/// Pin the monitor chosen on first use; never follow a replacement route or private session.
pub(crate) struct DesktopAudio {
    generation: u64,
    recording: Option<(Monitor, Recording)>,
}

// Like WindowAudio, the non-Send Pulse objects are created and used solely on the audio thread.
unsafe impl Send for DesktopAudio {}

impl DesktopAudio {
    pub(crate) fn open() -> Result<Self, String> {
        if crate::display::current().is_some() {
            return Err("private display playback is not isolated".into());
        }
        Ok(Self {
            generation: crate::display::generation(),
            recording: None,
        })
    }

    fn same_seat(&self) -> bool {
        crate::display::current().is_none() && crate::display::generation() == self.generation
    }

    fn same_monitor(&self) -> bool {
        self.recording.as_ref().is_none_or(|(monitor, recording)| {
            recording.stream.as_ref().is_some_and(|stream| {
                stream.get_state() == StreamState::Ready
                    && stream.get_device_index() == Some(monitor.source)
                    && stream.get_device_name().as_deref() == Some(monitor.name.as_str())
            })
        })
    }
}

impl AudioSource for DesktopAudio {
    fn is_current(&self) -> bool {
        self.same_seat() && self.same_monitor()
    }

    fn next_samples(&mut self) -> Option<Vec<i16>> {
        if !self.is_current() {
            return None;
        }
        if self.recording.is_none() {
            let start = (|| -> Result<_, String> {
                let mut recording = Recording::connect()?;
                let monitor = recording.desktop_monitor()?;
                recording.record(None, &monitor.name)?;
                Ok((monitor, recording))
            })();
            self.recording = match start {
                Ok(recording) => Some(recording),
                Err(e) => {
                    eprintln!("desktop sound: {e}");
                    return None;
                }
            };
        }
        if !self.is_current() {
            return None;
        }
        let (monitor, recording) = self.recording.as_mut()?;
        // Refuse a route change instead of moving the capture. Check the exact
        // sink + monitor identity again even when a server reuses a name.
        match recording.desktop_monitor() {
            Ok(current) if current == *monitor => {}
            Ok(_) => {
                eprintln!("desktop sound: playback route changed");
                return None;
            }
            Err(e) => {
                eprintln!("desktop sound: playback route could not be verified: {e}");
                return None;
            }
        }
        let samples = match recording.read(Duration::from_millis(100)) {
            Ok(Some(samples)) => samples,
            Ok(None) => {
                eprintln!("desktop sound: monitor stream ended");
                return None;
            }
            Err(e) => {
                eprintln!("desktop sound: monitor read failed: {e}");
                return None;
            }
        };
        if self.is_current() {
            Some(samples)
        } else {
            None
        }
    }
}

#[cfg(test)]
mod hole_tests {
    use super::push_hole_silence;

    #[test]
    fn hole_between_data_keeps_count_and_order() {
        let mut samples = vec![1, -2, 3, 4];
        push_hole_silence(&mut samples, 3 * 4).unwrap();
        samples.extend([5, 6]);
        assert_eq!(samples, [1, -2, 3, 4, 0, 0, 0, 0, 0, 0, 5, 6]);
    }

    #[test]
    fn whole_frame_hole_is_silent_stereo_frame() {
        let mut samples = Vec::new();
        push_hole_silence(&mut samples, 4).unwrap();
        assert_eq!(samples, [0, 0]);
    }

    #[test]
    fn partial_frame_is_dropped() {
        let mut samples = Vec::new();
        push_hole_silence(&mut samples, 7).unwrap();
        assert_eq!(samples, [0, 0]);
        push_hole_silence(&mut samples, 3).unwrap();
        assert_eq!(samples.len(), 2);
    }
}

#[cfg(test)]
mod desktop_audio_tests {
    use super::*;
    use std::io::Write;
    use std::process::{Command, Stdio};

    fn play_tone(sink: &str) -> (std::process::Child, std::thread::JoinHandle<()>) {
        let mut player = Command::new("pacat")
            .args([
                "--playback",
                "--raw",
                "--rate=48000",
                "--channels=2",
                "--format=s16le",
            ])
            .arg(format!("--device={sink}"))
            .stdin(Stdio::piped())
            .spawn()
            .unwrap();
        let mut stdin = player.stdin.take().unwrap();
        let writer = std::thread::spawn(move || {
            let signal: Vec<u8> = (0..96_000)
                .flat_map(|i| {
                    let sample = ((i as f32 * 440.0 * std::f32::consts::TAU / 48_000.0).sin()
                        * 8000.0) as i16;
                    [sample, sample].into_iter().flat_map(i16::to_le_bytes)
                })
                .collect();
            stdin.write_all(&signal).unwrap();
        });
        (player, writer)
    }

    /// Must run only against the explicitly named disposable server. The test
    /// does not open any real recording device or compositor.
    #[test]
    #[ignore = "requires the isolated virtual Pulse server"]
    fn desktop_monitor_captures_only_selected_playback_and_stops_on_route_change() {
        assert_eq!(
            std::env::var("WINDOWCAST_TEST_PULSE_NULL").as_deref(),
            Ok("1")
        );
        let server = std::env::var("PULSE_SERVER").unwrap();
        assert!(
            server.starts_with("unix:/tmp/windowcast-test-pulse.")
                && server.ends_with("/native.sock")
        );
        let mut recording = Recording::connect().expect("isolated Pulse server");
        let monitor = recording.desktop_monitor().expect("playback monitor");
        assert_eq!(monitor.name, "wc_playback.monitor");
        drop(recording);
        let mut audio = DesktopAudio::open().unwrap();
        assert!(audio.next_samples().is_some());
        // The other sink's monitor is the default recording source. Real
        // playback on that sink must not leak into the chosen sink's capture.
        let (mut decoy, writer) = play_tone("wc_decoy");
        // Keep reading the admitted monitor as a real host would. Pausing
        // the capture while the decoy drains can overrun its Pulse buffer.
        let deadline = Instant::now() + Duration::from_secs(10);
        let decoy_status = loop {
            let samples = audio.next_samples().expect("selected monitor still bound");
            assert!(
                samples.iter().all(|s| s.unsigned_abs() < 1000),
                "decoy source leaked"
            );
            if let Some(status) = decoy.try_wait().unwrap() {
                break status;
            }
            assert!(Instant::now() < deadline, "decoy playback did not finish");
        };
        writer.join().unwrap();
        assert!(decoy_status.success());
        let (mut player, writer) = play_tone("wc_playback");
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut heard_playback = false;
        while Instant::now() < deadline {
            let samples = audio.next_samples().expect("monitor still bound");
            if samples.iter().any(|s| s.unsigned_abs() > 1000) {
                heard_playback = true;
                break;
            }
        }
        assert!(
            heard_playback,
            "no synthetic playback signal reached the verified monitor"
        );
        // A second playback route is not silently selected.
        assert!(Command::new("pactl")
            .args(["set-default-sink", "wc_decoy"])
            .status()
            .unwrap()
            .success());
        assert!(
            audio.next_samples().is_none(),
            "the old stream must end on sink change"
        );
        writer.join().unwrap();
        assert!(player.wait().unwrap().success());
        assert!(Command::new("pactl")
            .args(["set-default-sink", "wc_playback"])
            .status()
            .unwrap()
            .success());
        let audio = DesktopAudio::open().unwrap();
        // Changing the served compositor invalidates even an unopened source.
        crate::display::set(Some(crate::display::Display {
            name: "synthetic-private".into(),
            wayland: "/tmp/nonexistent-wayland".into(),
            sway: "/tmp/nonexistent-sway".into(),
        }));
        assert!(!audio.is_current());
        assert!(DesktopAudio::open().is_err());
        crate::display::set(None);
        assert!(
            !audio.is_current(),
            "returning to the old seat does not revive a source"
        );
    }
}
