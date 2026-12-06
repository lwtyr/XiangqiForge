//! In-memory board impacts and embedded voice cues. The UI never waits for audio.

use std::collections::VecDeque;
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
#[cfg(any(windows, test))]
use std::time::{Duration, Instant};

const QUEUE_CAPACITY: usize = 8;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SoundCue {
    Move,
    Capture,
    Check,
    Finish,
    Undo,
}

/// Only small in-memory state changes occur on the caller's thread. Stop,
/// settings changes and shutdown bypass the bounded cue queue. Drop detaches;
/// native cancellation and buffer cleanup belong to the worker.
pub struct AudioPlayer {
    shared: Arc<Shared>,
}

impl AudioPlayer {
    pub fn new(wake: Arc<dyn Fn() + Send + Sync>) -> Self {
        // Unit tests cannot accidentally open a device, even through app setup.
        #[cfg(test)]
        {
            Self::silent_with_wake(wake)
        }
        #[cfg(not(test))]
        {
            let player = Self::idle(wake, Self::supported());
            #[cfg(windows)]
            {
                let shared = player.shared.clone();
                let started = std::thread::Builder::new()
                    .name("xiangqi-audio".into())
                    .spawn(move || {
                        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                            Worker::new(shared.clone(), NativeBackend::default()).run();
                        }));
                        if result.is_err() {
                            shared.fail("音效工作线程意外停止".into());
                        }
                    });
                if let Err(error) = started {
                    player.shared.fail(format!("无法启动音效工作线程：{error}"));
                }
                // Dropping the JoinHandle never waits for the worker.
            }
            player
        }
    }

    pub fn supported() -> bool {
        cfg!(windows)
    }

    pub fn set_settings(&self, enabled: bool, volume: u8) {
        let mut state = lock(&self.shared.state);
        let volume = volume.min(100);
        if state.shutdown || (state.enabled == enabled && state.volume == volume) {
            return;
        }
        state.enabled = enabled;
        state.volume = volume;
        state.invalidate();
        self.shared.changed.notify_one();
    }

    pub fn play(&self, cue: SoundCue) {
        let mut state = lock(&self.shared.state);
        if !state.audible() {
            return;
        }
        #[cfg(test)]
        if let Some(played) = &mut state.played {
            played.push(cue);
            return;
        }
        if state.pending.len() == QUEUE_CAPACITY {
            return;
        }
        let request = Request {
            cue,
            epoch: state.epoch,
            volume: state.volume,
        };
        state.pending.push_back(request);
        self.shared.changed.notify_one();
    }

    /// Invalidates queued work and interrupts playback, but accepts later cues.
    pub fn stop(&self) {
        let mut state = lock(&self.shared.state);
        state.invalidate();
        self.shared.changed.notify_one();
    }

    /// Permanent and idempotent. No queue slot or worker join is needed.
    pub fn shutdown(&self) {
        let mut state = lock(&self.shared.state);
        if !state.shutdown {
            state.shutdown = true;
            state.invalidate();
            self.shared.changed.notify_one();
        }
    }

    pub fn poll_notice(&self) -> Option<String> {
        lock(&self.shared.state).notice.take()
    }

    /// One-time evidence of backend acceptance, not proof of audible output.
    /// Silent test recording and unsupported platforms never report success.
    pub fn poll_status(&self) -> Option<String> {
        lock(&self.shared.state).status.take()
    }

    fn idle(wake: Arc<dyn Fn() + Send + Sync>, available: bool) -> Self {
        Self {
            shared: Arc::new(Shared {
                state: Mutex::new(State {
                    pending: VecDeque::with_capacity(QUEUE_CAPACITY),
                    enabled: true,
                    volume: 35,
                    epoch: 0,
                    shutdown: false,
                    available,
                    failed: false,
                    notice: None,
                    status: None,
                    playback_reported: false,
                    #[cfg(test)]
                    played: None,
                }),
                changed: Condvar::new(),
                wake,
            }),
        }
    }

    #[cfg(test)]
    pub(crate) fn silent() -> Self {
        Self::silent_with_wake(Arc::new(|| {}))
    }

    #[cfg(test)]
    fn silent_with_wake(wake: Arc<dyn Fn() + Send + Sync>) -> Self {
        let player = Self::idle(wake, true);
        lock(&player.shared.state).played = Some(Vec::new());
        player
    }

    #[cfg(test)]
    pub(crate) fn take_played(&self) -> Vec<SoundCue> {
        lock(&self.shared.state)
            .played
            .as_mut()
            .map(std::mem::take)
            .unwrap_or_default()
    }

    #[cfg(test)]
    pub(crate) fn fail_for_test(&self, message: impl Into<String>) {
        self.shared.fail(message.into());
    }
}

impl Drop for AudioPlayer {
    fn drop(&mut self) {
        self.shutdown();
    }
}

#[derive(Clone, Copy, Debug)]
#[cfg_attr(not(any(windows, test)), allow(dead_code))]
struct Request {
    cue: SoundCue,
    epoch: u64,
    volume: u8,
}

struct State {
    pending: VecDeque<Request>,
    enabled: bool,
    volume: u8,
    epoch: u64,
    shutdown: bool,
    available: bool,
    failed: bool,
    notice: Option<String>,
    status: Option<String>,
    #[cfg_attr(not(any(windows, test)), allow(dead_code))]
    playback_reported: bool,
    #[cfg(test)]
    played: Option<Vec<SoundCue>>,
}

impl State {
    fn audible(&self) -> bool {
        self.available && self.enabled && self.volume != 0 && !self.shutdown && !self.failed
    }

    fn invalidate(&mut self) {
        self.epoch = self.epoch.wrapping_add(1);
        self.pending.clear();
    }
}

struct Shared {
    state: Mutex<State>,
    changed: Condvar,
    #[cfg_attr(not(any(windows, test)), allow(dead_code))]
    wake: Arc<dyn Fn() + Send + Sync>,
}

impl Shared {
    #[cfg(any(windows, test))]
    fn accepted(&self) {
        {
            let mut state = lock(&self.state);
            if state.playback_reported {
                return;
            }
            state.playback_reported = true;
            state.status = Some("音效播放接口已接受请求 / Audio backend accepted playback".into());
        }
        (self.wake)();
    }

    #[cfg(any(windows, test))]
    fn fail(&self, message: String) {
        {
            let mut state = lock(&self.state);
            if state.failed {
                return;
            }
            state.failed = true;
            state.invalidate();
            state.notice = Some(format!("本次运行无法播放音效：{message}"));
            self.changed.notify_one();
        }
        // The callback can request repaint or inspect notices without deadlock.
        (self.wake)();
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

#[cfg(any(windows, test))]
trait Backend {
    fn play(&mut self, wave: Wave) -> Result<(), String>;
    fn stop(&mut self) -> Result<(), String>;
}

#[cfg(any(windows, test))]
enum Action {
    Play(Request),
    Stop,
    Quit,
    Wait(Option<Instant>),
}

#[cfg(any(windows, test))]
struct Worker<B> {
    shared: Arc<Shared>,
    backend: B,
    playing: Option<(u64, Instant)>,
}

#[cfg(any(windows, test))]
impl<B: Backend> Worker<B> {
    fn new(shared: Arc<Shared>, backend: B) -> Self {
        Self {
            shared,
            backend,
            playing: None,
        }
    }

    fn run(mut self) {
        loop {
            let action = {
                let mut state = lock(&self.shared.state);
                loop {
                    match self.next_action(&mut state, Instant::now()) {
                        Action::Wait(Some(deadline)) => {
                            state = self
                                .shared
                                .changed
                                .wait_timeout(
                                    state,
                                    deadline.saturating_duration_since(Instant::now()),
                                )
                                .unwrap_or_else(|poisoned| poisoned.into_inner())
                                .0;
                        }
                        Action::Wait(None) => {
                            state = self
                                .shared
                                .changed
                                .wait(state)
                                .unwrap_or_else(|poisoned| poisoned.into_inner());
                        }
                        action => break action,
                    }
                }
            };
            if !self.execute(action, Instant::now) {
                return;
            }
        }
    }

    fn next_action(&self, state: &mut State, now: Instant) -> Action {
        if state.shutdown || state.failed {
            return Action::Quit;
        }
        if let Some((epoch, deadline)) = self.playing {
            return if epoch != state.epoch || now >= deadline {
                Action::Stop
            } else {
                Action::Wait(Some(deadline))
            };
        }
        while let Some(request) = state.pending.pop_front() {
            if state.audible() && request.epoch == state.epoch {
                return Action::Play(request);
            }
        }
        Action::Wait(None)
    }

    fn execute(&mut self, action: Action, now: impl FnOnce() -> Instant) -> bool {
        match action {
            Action::Play(request) => {
                let prepared = Wave::new(request.cue, request.volume);
                // Decoding, synthesis and native calls run outside the control
                // lock. Recheck before native startup so a stop racing it is
                // handled before another cue.
                {
                    let state = lock(&self.shared.state);
                    if !state.audible() || state.epoch != request.epoch {
                        return true;
                    }
                }
                let wave = match prepared {
                    Ok(wave) => wave,
                    Err(error) => {
                        let _ = self.backend.stop();
                        self.shared.fail(error);
                        return false;
                    }
                };
                let duration = wave.duration;
                if let Err(error) = self.backend.play(wave) {
                    let _ = self.backend.stop();
                    self.shared.fail(error);
                    return false;
                }
                // Native startup may take longer than a short cue. Start its
                // duration only after the backend has accepted playback.
                self.playing = Some((request.epoch, now() + duration));
                self.shared.accepted();
            }
            Action::Stop | Action::Quit => {
                self.playing = None;
                if let Err(error) = self.backend.stop() {
                    self.shared.fail(error);
                    return false;
                }
                if matches!(action, Action::Quit) {
                    return false;
                }
            }
            Action::Wait(_) => unreachable!("waiting belongs to the worker's condition variable"),
        }
        true
    }
}

#[cfg(any(windows, test))]
const SAMPLE_RATE: u32 = 22_050;
#[cfg(any(windows, test))]
const MOVE_VOICE: &[u8] = include_bytes!("../assets/audio/move.wav");
#[cfg(any(windows, test))]
const CAPTURE_VOICE: &[u8] = include_bytes!("../assets/audio/capture.wav");
#[cfg(any(windows, test))]
const CHECK_VOICE: &[u8] = include_bytes!("../assets/audio/check.wav");

/// DWORD-aligned, owned RIFF data. Its allocation never moves while WinMM may
/// read it, and the native backend releases it only after a successful stop.
#[cfg(any(windows, test))]
struct Wave {
    words: Box<[u32]>,
    duration: Duration,
}

#[cfg(any(windows, test))]
impl Wave {
    fn new(cue: SoundCue, volume: u8) -> Result<Self, String> {
        cue_samples(cue, volume).map(|samples| Self::from_samples(&samples))
    }

    fn from_samples(samples: &[i16]) -> Self {
        let data_bytes = (samples.len() * 2) as u32;
        let mut bytes = Vec::with_capacity((44 + data_bytes as usize + 3) & !3);
        bytes.extend_from_slice(b"RIFF");
        bytes.extend_from_slice(&(36 + data_bytes).to_le_bytes());
        bytes.extend_from_slice(b"WAVEfmt ");
        bytes.extend_from_slice(&16_u32.to_le_bytes());
        bytes.extend_from_slice(&1_u16.to_le_bytes()); // PCM
        bytes.extend_from_slice(&1_u16.to_le_bytes()); // mono
        bytes.extend_from_slice(&SAMPLE_RATE.to_le_bytes());
        bytes.extend_from_slice(&(SAMPLE_RATE * 2).to_le_bytes());
        bytes.extend_from_slice(&2_u16.to_le_bytes());
        bytes.extend_from_slice(&16_u16.to_le_bytes());
        bytes.extend_from_slice(b"data");
        bytes.extend_from_slice(&data_bytes.to_le_bytes());
        for sample in samples {
            bytes.extend_from_slice(&sample.to_le_bytes());
        }
        // An odd number of i16 samples needs two storage bytes after the RIFF.
        // Padding is not PCM: neither the chunk lengths nor duration include it.
        bytes.resize((bytes.len() + 3) & !3, 0);
        let words = bytes
            .chunks_exact(4)
            .map(|chunk| u32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]))
            .collect::<Vec<_>>()
            .into_boxed_slice();
        Self {
            words,
            duration: Duration::from_secs_f64(samples.len() as f64 / SAMPLE_RATE as f64),
        }
    }

    #[cfg(test)]
    fn bytes(&self) -> Vec<u8> {
        self.words
            .iter()
            .flat_map(|word| word.to_le_bytes())
            .collect()
    }
}

/// Accept only the generator's canonical 44-byte header and complete mono PCM.
/// Extra chunks, inconsistent lengths or a different format are asset errors,
/// reported through the worker's normal failure path rather than a GUI panic.
#[cfg(any(windows, test))]
fn decode_voice_wav(bytes: &[u8]) -> Result<Vec<i16>, &'static str> {
    if bytes.len() < 44 {
        return Err("WAV header is truncated");
    }
    if &bytes[..4] != b"RIFF" || &bytes[8..16] != b"WAVEfmt " || &bytes[36..40] != b"data" {
        return Err("WAV requires canonical RIFF/WAVE, fmt and data chunks");
    }
    // All fixed-offset reads are bounded by the complete header check above.
    let short = |offset| u16::from_le_bytes([bytes[offset], bytes[offset + 1]]);
    let word = |offset| {
        u32::from_le_bytes([
            bytes[offset],
            bytes[offset + 1],
            bytes[offset + 2],
            bytes[offset + 3],
        ])
    };
    if u64::from(word(4)) + 8 != bytes.len() as u64 {
        return Err("WAV RIFF length does not match the asset");
    }
    if word(16) != 16 || short(20) != 1 || short(22) != 1 {
        return Err("WAV must contain a 16-byte mono PCM format chunk");
    }
    if word(24) != SAMPLE_RATE || word(28) != SAMPLE_RATE * 2 {
        return Err("WAV must use 22050 Hz with a 44100-byte/s data rate");
    }
    if short(32) != 2 || short(34) != 16 {
        return Err("WAV must use 16-bit samples with two-byte block alignment");
    }
    let data_bytes = word(40);
    if data_bytes == 0 || !data_bytes.is_multiple_of(2) {
        return Err("WAV data must contain complete, nonempty 16-bit samples");
    }
    if u64::from(data_bytes) + 44 != bytes.len() as u64 {
        return Err("WAV data length does not match the asset");
    }
    Ok(bytes[44..]
        .chunks_exact(2)
        .map(|sample| i16::from_le_bytes([sample[0], sample[1]]))
        .collect())
}

#[cfg(any(windows, test))]
fn cue_samples(cue: SoundCue, volume: u8) -> Result<Vec<i16>, String> {
    let mut samples =
        match cue {
            SoundCue::Move => decode_voice_wav(MOVE_VOICE)
                .map_err(|error| format!("内置落子音效无效：{error}"))?,
            SoundCue::Capture => decode_voice_wav(CAPTURE_VOICE)
                .map_err(|error| format!("内置吃子音效无效：{error}"))?,
            SoundCue::Check => decode_voice_wav(CHECK_VOICE)
                .map_err(|error| format!("内置将军语音无效：{error}"))?,
            SoundCue::Finish => synthesize_tones(
                340,
                &[
                    (0.0, 523.25, 21.0, 0.38),
                    (0.10, 659.25, 24.0, 0.34),
                    (0.20, 783.99, 25.0, 0.32),
                ],
            ),
            SoundCue::Undo => {
                synthesize_tones(130, &[(0.0, 510.0, 35.0, 0.40), (0.045, 390.0, 42.0, 0.27)])
            }
        };
    // Apply application volume once, linearly, with nearest-integer rounding.
    // Integer arithmetic also preserves every source PCM sample at 100%.
    let gain = i32::from(volume.min(100));
    for sample in &mut samples {
        if gain == 100 {
            continue;
        }
        let scaled = i32::from(*sample) * gain;
        *sample = ((scaled + scaled.signum() * 50) / 100) as i16;
    }
    Ok(samples)
}

#[cfg(any(windows, test))]
fn synthesize_tones(milliseconds: u32, tones: &[(f32, f32, f32, f32)]) -> Vec<i16> {
    // Retain the original Finish/Undo sample counts, envelopes and headroom.
    let count = ((SAMPLE_RATE * milliseconds / 1000) & !1) as usize;
    (0..count)
        .map(|index| {
            let t = index as f32 / SAMPLE_RATE as f32;
            let signal: f32 = tones
                .iter()
                .map(|(start, frequency, decay, amplitude)| {
                    amplitude * tone(t, *start, *frequency, *decay)
                })
                .sum();
            let fade = ((count - 1 - index) as f32 / (SAMPLE_RATE as f32 * 0.008)).min(1.0);
            (signal * 0.62 * fade * i16::MAX as f32).round() as i16
        })
        .collect()
}

#[cfg(any(windows, test))]
fn tone(time: f32, start: f32, frequency: f32, decay: f32) -> f32 {
    if time < start {
        return 0.0;
    }
    let t = time - start;
    let phase = std::f32::consts::TAU * frequency * t;
    (phase.sin() + 0.12 * (phase * 2.76).sin()) * (-t * decay).exp() * (1.0 - (-t * 1400.0).exp())
}

#[cfg(all(windows, not(test)))]
#[derive(Default)]
struct NativeBackend {
    current: Option<Wave>,
}

#[cfg(all(windows, not(test)))]
impl Backend for NativeBackend {
    fn play(&mut self, wave: Wave) -> Result<(), String> {
        use windows_sys::Win32::Media::Audio::{PlaySoundW, SND_ASYNC, SND_MEMORY, SND_NODEFAULT};

        self.stop()?;
        self.current = Some(wave);
        let wave = self.current.as_ref().unwrap();
        // SAFETY: SND_MEMORY interprets this aligned pointer as a complete WAV,
        // not UTF-16. The allocation stays owned until PlaySoundW(NULL) succeeds.
        let started = unsafe {
            PlaySoundW(
                wave.words.as_ptr().cast(),
                std::ptr::null_mut(),
                SND_ASYNC | SND_MEMORY | SND_NODEFAULT,
            )
        };
        if started == 0 {
            Err("Windows 无法开始播放音效".into())
        } else {
            Ok(())
        }
    }

    fn stop(&mut self) -> Result<(), String> {
        use windows_sys::Win32::Media::Audio::PlaySoundW;

        if self.current.is_none() {
            return Ok(());
        }
        // SAFETY: NULL requests cancellation. Current WAV memory remains live
        // throughout this call and is released only after successful cancellation.
        let stopped = unsafe { PlaySoundW(std::ptr::null(), std::ptr::null_mut(), 0) };
        if stopped == 0 {
            return Err("Windows 无法停止播放音效".into());
        }
        self.current = None;
        Ok(())
    }
}

#[cfg(all(windows, not(test)))]
impl Drop for NativeBackend {
    fn drop(&mut self) {
        if self.stop().is_err() {
            // A broken driver must not turn asynchronous playback into use-after-
            // free. At most one short WAV is retained until process exit.
            if let Some(wave) = self.current.take() {
                std::mem::forget(wave);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::mpsc;

    const CUES: [SoundCue; 5] = [
        SoundCue::Move,
        SoundCue::Capture,
        SoundCue::Check,
        SoundCue::Finish,
        SoundCue::Undo,
    ];

    #[derive(Default)]
    struct FakeBackend {
        events: Vec<&'static str>,
        fail_play: bool,
        fail_stop: bool,
        on_play: Option<Box<dyn FnOnce()>>,
    }

    impl Backend for FakeBackend {
        fn play(&mut self, wave: Wave) -> Result<(), String> {
            assert!(wave.bytes().starts_with(b"RIFF"));
            self.events.push("play");
            if let Some(callback) = self.on_play.take() {
                callback();
            }
            if self.fail_play {
                Err("fake playback failure".into())
            } else {
                Ok(())
            }
        }

        fn stop(&mut self) -> Result<(), String> {
            self.events.push("stop");
            if self.fail_stop {
                Err("fake stop failure".into())
            } else {
                Ok(())
            }
        }
    }

    fn queued() -> AudioPlayer {
        // No thread is created: each test drives the worker explicitly.
        AudioPlayer::idle(Arc::new(|| {}), true)
    }

    fn next(worker: &Worker<FakeBackend>, now: Instant) -> Action {
        worker.next_action(&mut lock(&worker.shared.state), now)
    }

    fn step(worker: &mut Worker<FakeBackend>, now: Instant) -> bool {
        worker.execute(next(worker, now), || now)
    }

    #[test]
    fn silent_recorder_obeys_settings_stop_and_permanent_shutdown() {
        let player = AudioPlayer::silent();
        for cue in CUES {
            player.play(cue);
        }
        assert_eq!(player.take_played(), CUES);
        assert!(player.poll_status().is_none());
        assert!(player.take_played().is_empty());
        player.set_settings(false, 35);
        player.play(SoundCue::Move);
        player.set_settings(true, 0);
        player.play(SoundCue::Capture);
        assert!(player.take_played().is_empty());
        player.set_settings(true, 255);
        assert_eq!(lock(&player.shared.state).volume, 100);
        player.stop();
        player.play(SoundCue::Undo);
        assert_eq!(player.take_played(), [SoundCue::Undo]);
        player.shutdown();
        player.shutdown();
        player.set_settings(true, 100);
        player.stop();
        player.play(SoundCue::Finish);
        assert!(player.take_played().is_empty());
    }

    #[test]
    fn new_is_also_device_free_in_unit_tests() {
        let player = AudioPlayer::new(Arc::new(|| {}));
        assert_eq!(AudioPlayer::supported(), cfg!(windows));
        player.play(SoundCue::Move);
        assert_eq!(player.take_played(), [SoundCue::Move]);
        let unsupported = AudioPlayer::idle(Arc::new(|| {}), false);
        unsupported.play(SoundCue::Move);
        assert!(lock(&unsupported.shared.state).pending.is_empty());
        assert!(unsupported.poll_notice().is_none());
    }

    #[test]
    fn full_queue_cannot_block_stop_mute_or_shutdown() {
        let player = queued();
        for _ in 0..QUEUE_CAPACITY + 10 {
            player.play(SoundCue::Move);
        }
        assert_eq!(lock(&player.shared.state).pending.len(), QUEUE_CAPACITY);
        let old_epoch = lock(&player.shared.state).epoch;
        player.stop();
        assert!(lock(&player.shared.state).pending.is_empty());
        assert_ne!(lock(&player.shared.state).epoch, old_epoch);
        for _ in 0..QUEUE_CAPACITY {
            player.play(SoundCue::Move);
        }
        player.set_settings(false, 35);
        assert!(lock(&player.shared.state).pending.is_empty());
        player.set_settings(true, 35);
        for _ in 0..QUEUE_CAPACITY {
            player.play(SoundCue::Move);
        }
        player.shutdown();
        let state = lock(&player.shared.state);
        assert!(state.shutdown);
        assert!(state.pending.is_empty());
    }

    #[test]
    fn stop_cancels_current_and_dequeued_work_but_allows_later_playback() {
        let player = queued();
        let mut worker = Worker::new(player.shared.clone(), FakeBackend::default());
        let now = Instant::now();
        player.play(SoundCue::Move);
        let dequeued = next(&worker, now);
        player.stop();
        assert!(worker.execute(dequeued, || now));
        assert!(worker.backend.events.is_empty());
        player.play(SoundCue::Capture);
        assert!(step(&mut worker, now));
        player.play(SoundCue::Finish);
        player.stop();
        assert!(step(&mut worker, now));
        assert_eq!(worker.backend.events, ["play", "stop"]);
        assert!(matches!(next(&worker, now), Action::Wait(None)));
        player.play(SoundCue::Undo);
        assert!(step(&mut worker, now));
        assert_eq!(worker.backend.events, ["play", "stop", "play"]);
    }

    #[test]
    fn mute_zero_and_gain_changes_interrupt_current_audio() {
        for settings in [(false, 35), (true, 0), (true, 80)] {
            let player = queued();
            let mut worker = Worker::new(player.shared.clone(), FakeBackend::default());
            let now = Instant::now();
            player.play(SoundCue::Move);
            assert!(step(&mut worker, now));
            player.play(SoundCue::Check);
            player.set_settings(settings.0, settings.1);
            assert!(step(&mut worker, now));
            assert_eq!(worker.backend.events, ["play", "stop"]);
            assert!(matches!(next(&worker, now), Action::Wait(None)));
        }
    }

    #[test]
    fn native_start_racing_stop_is_cancelled_before_another_cue() {
        let player = queued();
        let shared = player.shared.clone();
        let backend = FakeBackend {
            on_play: Some(Box::new(move || lock(&shared.state).invalidate())),
            ..FakeBackend::default()
        };
        let mut worker = Worker::new(player.shared.clone(), backend);
        let now = Instant::now();
        player.play(SoundCue::Move);
        player.play(SoundCue::Check);
        assert!(step(&mut worker, now));
        assert!(step(&mut worker, now));
        assert_eq!(worker.backend.events, ["play", "stop"]);
        assert!(matches!(next(&worker, now), Action::Wait(None)));
    }

    #[test]
    fn worker_skips_stale_epochs_and_finishes_before_next_playback() {
        for cue in [SoundCue::Capture, SoundCue::Check] {
            let player = queued();
            let mut worker = Worker::new(player.shared.clone(), FakeBackend::default());
            let now = Instant::now();
            player.play(SoundCue::Move);
            let stale = lock(&player.shared.state).pending.pop_front().unwrap();
            player.stop();
            lock(&player.shared.state).pending.push_back(stale);
            assert!(matches!(next(&worker, now), Action::Wait(None)));
            player.play(cue);
            player.play(SoundCue::Finish);
            assert!(step(&mut worker, now));
            let deadline = now + Wave::new(cue, 35).unwrap().duration;
            assert!(matches!(next(&worker, now), Action::Wait(Some(end)) if end == deadline));
            assert!(matches!(
                next(&worker, deadline - Duration::from_nanos(1)),
                Action::Wait(Some(end)) if end == deadline
            ));
            assert!(matches!(next(&worker, deadline), Action::Stop));
            assert!(step(&mut worker, deadline));
            assert!(step(&mut worker, deadline));
            assert_eq!(worker.backend.events, ["play", "stop", "play"]);
            player.shutdown();
            assert!(!step(&mut worker, deadline));
            assert_eq!(worker.backend.events, ["play", "stop", "play", "stop"]);
        }
    }

    #[test]
    fn delayed_backend_acceptance_keeps_the_full_cue_duration() {
        let player = queued();
        let requested = Instant::now();
        let accepted = requested + Duration::from_secs(2);
        let clock = std::rc::Rc::new(std::cell::Cell::new(requested));
        let backend_clock = clock.clone();
        let backend = FakeBackend {
            // Simulate startup taking longer than the whole cue, without sleep.
            on_play: Some(Box::new(move || backend_clock.set(accepted))),
            ..FakeBackend::default()
        };
        let mut worker = Worker::new(player.shared.clone(), backend);
        let duration = Wave::new(SoundCue::Move, 35).unwrap().duration;
        player.play(SoundCue::Move);
        let action = next(&worker, requested);
        assert!(worker.execute(action, || clock.get()));
        assert_eq!(clock.get(), accepted);
        let deadline = worker.playing.unwrap().1;
        assert_eq!(deadline, accepted + duration);
        assert!(matches!(next(&worker, accepted), Action::Wait(Some(end)) if end == deadline));
        assert!(matches!(
            next(&worker, deadline - Duration::from_nanos(1)),
            Action::Wait(Some(end)) if end == deadline
        ));
        assert!(matches!(next(&worker, deadline), Action::Stop));
        assert!(step(&mut worker, deadline));
        assert_eq!(worker.backend.events, ["play", "stop"]);
    }

    #[test]
    fn backend_acceptance_is_reported_and_wakes_only_once() {
        let wakes = Arc::new(AtomicUsize::new(0));
        let count = wakes.clone();
        let player = AudioPlayer::idle(
            Arc::new(move || {
                count.fetch_add(1, Ordering::Relaxed);
            }),
            true,
        );
        let mut worker = Worker::new(player.shared.clone(), FakeBackend::default());
        let now = Instant::now();
        player.play(SoundCue::Move);
        assert!(player.poll_status().is_none());
        assert!(step(&mut worker, now));
        assert_eq!(
            player.poll_status().as_deref(),
            Some("音效播放接口已接受请求 / Audio backend accepted playback")
        );
        assert!(player.poll_status().is_none());
        player.stop();
        assert!(step(&mut worker, now));
        player.play(SoundCue::Capture);
        assert!(step(&mut worker, now));
        assert!(player.poll_status().is_none());
        assert!(player.poll_notice().is_none());
        assert_eq!(wakes.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn backend_failures_degrade_once_clear_queue_and_wake_ui() {
        let wakes = Arc::new(AtomicUsize::new(0));
        let count = wakes.clone();
        let player = AudioPlayer::idle(
            Arc::new(move || {
                count.fetch_add(1, Ordering::Relaxed);
            }),
            true,
        );
        let backend = FakeBackend {
            fail_play: true,
            ..FakeBackend::default()
        };
        let mut worker = Worker::new(player.shared.clone(), backend);
        player.play(SoundCue::Move);
        player.play(SoundCue::Check);
        assert!(!step(&mut worker, Instant::now()));
        assert_eq!(worker.backend.events, ["play", "stop"]);
        assert!(player
            .poll_notice()
            .unwrap()
            .contains("本次运行无法播放音效：fake playback failure"));
        assert!(player.poll_notice().is_none());
        player.fail_for_test("second error");
        player.set_settings(true, 100);
        player.play(SoundCue::Move);
        assert!(lock(&player.shared.state).pending.is_empty());
        assert!(player.poll_notice().is_none());
        assert_eq!(wakes.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn stop_failure_is_reported_and_drop_requests_shutdown_without_joining() {
        let player = queued();
        let backend = FakeBackend {
            fail_stop: true,
            ..FakeBackend::default()
        };
        let mut worker = Worker::new(player.shared.clone(), backend);
        let now = Instant::now();
        player.play(SoundCue::Move);
        assert!(step(&mut worker, now));
        player.stop();
        assert!(!step(&mut worker, now));
        assert!(player
            .poll_notice()
            .unwrap()
            .contains("本次运行无法播放音效：fake stop failure"));
        let shared = player.shared.clone();
        drop(player);
        assert!(lock(&shared.state).shutdown);
    }

    #[test]
    fn idle_worker_wakes_for_shutdown_without_any_queued_command() {
        let player = queued();
        let shared = player.shared.clone();
        let (done, completion) = mpsc::channel();
        let thread = std::thread::spawn(move || {
            // Construct the deliberately non-Send fake inside its worker.
            Worker::new(shared, FakeBackend::default()).run();
            done.send(()).unwrap();
        });
        player.shutdown();
        completion.recv_timeout(Duration::from_secs(2)).unwrap();
        thread.join().unwrap();
    }

    #[test]
    fn cue_pcm_is_bounded_distinct_and_linearly_scaled() {
        let mut previous = Vec::new();
        for cue in CUES {
            let full = cue_samples(cue, 100).unwrap();
            let max_ms = match cue {
                SoundCue::Move => 500,
                SoundCue::Capture => 800,
                SoundCue::Check => 600,
                SoundCue::Finish | SoundCue::Undo => 500,
            };
            assert!(full.len() > SAMPLE_RATE as usize / 20);
            assert!(full.len() <= (SAMPLE_RATE * max_ms / 1000) as usize);
            assert!(full.iter().any(|sample| sample.unsigned_abs() > 1000));
            let max_peak = full
                .iter()
                .map(|sample| sample.unsigned_abs())
                .max()
                .unwrap();
            match cue {
                SoundCue::Move | SoundCue::Capture | SoundCue::Check => {
                    assert!(max_peak <= 32_768);
                }
                SoundCue::Finish | SoundCue::Undo => assert!(max_peak < 30_000),
            }
            for volume in [0, 1, 35, 70, 100, 255] {
                let scaled = cue_samples(cue, volume).unwrap();
                assert_eq!(scaled.len(), full.len());
                for (source, actual) in full.iter().zip(scaled) {
                    let expected =
                        (f64::from(*source) * f64::from(volume.min(100)) / 100.0).round();
                    assert_eq!(actual, expected as i16, "{cue:?} at {volume}%");
                }
            }
            assert_ne!(full, previous);
            previous = full;
        }
    }

    #[test]
    fn imported_assets_preserve_source_pcm_duration_and_decode_tails() {
        for (cue, asset, expected_samples, expected_peak) in [
            (SoundCue::Move, MOVE_VOICE, 8952, 29953_u16),
            (SoundCue::Capture, CAPTURE_VOICE, 16947, 9216_u16),
            (SoundCue::Check, CHECK_VOICE, 10680, 13732_u16),
        ] {
            let source = decode_voice_wav(asset).unwrap();
            assert_eq!(source.len(), expected_samples);
            assert_eq!(asset.len(), 44 + expected_samples * 2);
            assert_eq!(cue_samples(cue, 100).unwrap(), source);
            assert_eq!(
                source.iter().map(|sample| sample.unsigned_abs()).max(),
                Some(expected_peak)
            );
            assert!(source.iter().any(|sample| sample.unsigned_abs() > 1000));

            let first_active = source
                .iter()
                .position(|sample| sample.unsigned_abs() > 100)
                .unwrap();
            let last_active = source
                .iter()
                .rposition(|sample| sample.unsigned_abs() > 100)
                .unwrap();
            assert!(first_active <= (SAMPLE_RATE * 60 / 1000) as usize);
            assert!(source.len() - 1 - last_active <= (SAMPLE_RATE * 30 / 1000) as usize);
            assert!(
                source
                    .iter()
                    .filter(|sample| sample.unsigned_abs() > 250)
                    .count()
                    > source.len() / 5
            );

            for volume in [0, 1, 35, 70, 100, 255] {
                let samples = cue_samples(cue, volume).unwrap();
                let wave = Wave::new(cue, volume).unwrap();
                assert_eq!(samples.len(), expected_samples);
                assert_eq!(
                    wave.duration,
                    Duration::from_secs_f64(expected_samples as f64 / SAMPLE_RATE as f64)
                );
                let bytes = wave.bytes();
                let riff_end = 44 + samples.len() * 2;
                assert_eq!(decode_voice_wav(&bytes[..riff_end]).unwrap(), samples);
                assert!(bytes[riff_end..].iter().all(|byte| *byte == 0));
            }
        }
    }

    #[test]
    fn canonical_voice_decoder_rejects_invalid_headers_and_all_truncations() {
        let mut valid = Wave::from_samples(&[0, 1200, -2400, 37, 0]).bytes();
        valid.truncate(54); // Exclude the two DWORD storage padding bytes.
        assert_eq!(decode_voice_wav(&valid).unwrap(), [0, 1200, -2400, 37, 0]);
        for end in 0..valid.len() {
            assert!(
                decode_voice_wav(&valid[..end]).is_err(),
                "truncated at {end}"
            );
        }
        let corruptions: &[(&str, usize, &[u8])] = &[
            ("RIFF tag", 0, b"RIFX"),
            ("WAVE tag", 8, b"XXXX"),
            ("format tag", 12, b"JUNK"),
            ("data tag", 36, b"LIST"),
            ("format length", 16, &18_u32.to_le_bytes()),
            ("PCM format", 20, &3_u16.to_le_bytes()),
            ("channel count", 22, &2_u16.to_le_bytes()),
            ("sample rate", 24, &44_100_u32.to_le_bytes()),
            ("byte rate", 28, &22_050_u32.to_le_bytes()),
            ("block alignment", 32, &4_u16.to_le_bytes()),
            ("sample bits", 34, &8_u16.to_le_bytes()),
            ("short RIFF length", 4, &44_u32.to_le_bytes()),
            ("oversized RIFF length", 4, &u32::MAX.to_le_bytes()),
            ("short data length", 40, &8_u32.to_le_bytes()),
            ("oversized data length", 40, &(u32::MAX - 1).to_le_bytes()),
        ];
        for (name, offset, replacement) in corruptions {
            let mut invalid = valid.clone();
            invalid[*offset..*offset + replacement.len()].copy_from_slice(replacement);
            assert!(
                decode_voice_wav(&invalid).is_err(),
                "accepted invalid {name}"
            );
        }
        let mut trailing = valid.clone();
        trailing.extend_from_slice(&[0, 0]);
        assert!(decode_voice_wav(&trailing).is_err());
        // Even when RIFF is consistent, undeclared trailing data is invalid.
        trailing[4..8].copy_from_slice(&48_u32.to_le_bytes());
        assert!(decode_voice_wav(&trailing).is_err());
        let mut partial_sample = valid.clone();
        partial_sample.pop();
        partial_sample[4..8].copy_from_slice(&45_u32.to_le_bytes());
        partial_sample[40..44].copy_from_slice(&9_u32.to_le_bytes());
        assert!(decode_voice_wav(&partial_sample).is_err());
        let mut empty = valid[..44].to_vec();
        empty[4..8].copy_from_slice(&36_u32.to_le_bytes());
        empty[40..44].copy_from_slice(&0_u32.to_le_bytes());
        assert!(decode_voice_wav(&empty).is_err());
    }

    #[test]
    fn odd_sample_storage_retains_the_last_sample_without_extending_pcm_or_duration() {
        for samples in [&[1234][..], &[123, -456, 7891][..]] {
            let wave = Wave::from_samples(samples);
            let bytes = wave.bytes();
            let riff_end = 44 + samples.len() * 2;
            assert_eq!(bytes.len(), riff_end + 2);
            assert_eq!(&bytes[riff_end..], &[0, 0]);
            assert_eq!(
                &bytes[riff_end - 2..riff_end],
                &samples.last().unwrap().to_le_bytes()
            );
            assert_eq!(
                u32::from_le_bytes(bytes[4..8].try_into().unwrap()) as usize + 8,
                riff_end
            );
            assert_eq!(
                u32::from_le_bytes(bytes[40..44].try_into().unwrap()) as usize,
                samples.len() * 2
            );
            assert_eq!(decode_voice_wav(&bytes[..riff_end]).unwrap(), samples);
            assert_eq!(wave.words.as_ptr() as usize % 4, 0);
            assert_eq!(
                wave.duration,
                Duration::from_secs_f64(samples.len() as f64 / SAMPLE_RATE as f64)
            );
        }
    }

    #[test]
    fn wav_headers_and_aligned_storage_match_pcm_samples() {
        for cue in CUES {
            let wave = Wave::new(cue, 35).unwrap();
            let bytes = wave.bytes();
            let samples = cue_samples(cue, 35).unwrap();
            let word = |offset| u32::from_le_bytes(bytes[offset..offset + 4].try_into().unwrap());
            let riff_end = 44 + samples.len() * 2;
            assert_eq!(&bytes[..4], b"RIFF");
            assert_eq!(word(4) as usize, riff_end - 8);
            assert_eq!(&bytes[8..16], b"WAVEfmt ");
            assert_eq!(word(16), 16);
            assert_eq!(&bytes[20..24], &[1, 0, 1, 0]);
            assert_eq!(word(24), SAMPLE_RATE);
            assert_eq!(word(28), SAMPLE_RATE * 2);
            assert_eq!(&bytes[32..36], &[2, 0, 16, 0]);
            assert_eq!(&bytes[36..40], b"data");
            assert_eq!(word(40) as usize, samples.len() * 2);
            assert_eq!(decode_voice_wav(&bytes[..riff_end]).unwrap(), samples);
            assert_eq!(bytes.len(), (riff_end + 3) & !3);
            assert!(bytes[riff_end..].iter().all(|byte| *byte == 0));
            assert_eq!(wave.words.as_ptr() as usize % 4, 0);
            assert_eq!(
                wave.duration,
                Duration::from_secs_f64(samples.len() as f64 / SAMPLE_RATE as f64)
            );
        }
    }
}
