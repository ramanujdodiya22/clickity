//! Mixing and the output stream. The stream is paused as soon as nothing is
//! playing, and closed after a while, so an idle keyboard costs no CPU.

use crate::{keys, pack::Pack};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{FromSample, SizedSample};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender, SyncSender};
use std::sync::Arc;
use std::time::Duration;

const VOICES: usize = 24;
const PAUSE_AFTER: Duration = Duration::from_millis(1500); // after the last sound ends
const CLOSE_AFTER: Duration = Duration::from_secs(30); // also picks up a new default device

pub static VOLUME: AtomicU32 = AtomicU32::new(70); // percent
/// Mouse-pack volume in percent; SAME_AS_KEYBOARD follows VOLUME.
pub static MOUSE_VOLUME: AtomicU32 = AtomicU32::new(SAME_AS_KEYBOARD);
pub const SAME_AS_KEYBOARD: u32 = u32::MAX;
/// Plays each sound up to 4% faster or slower, so repeats differ.
pub static PITCH_VARIATION: AtomicBool = AtomicBool::new(false);
/// For packs with no release sounds: a quiet, higher copy of the press.
pub static SYNTH_RELEASE: AtomicBool = AtomicBool::new(false);

pub enum Msg {
    Key {
        key: u8,
        pressed: bool,
    },
    LoadKb(Arc<Pack>),
    LoadMouse(Arc<Pack>),
    /// Plays one sample from a pack that is not loaded.
    #[cfg_attr(not(windows), allow(dead_code))]
    Preview(Arc<Pack>),
    /// Turns the keyboard (false) or mouse (true) sounds off.
    #[cfg_attr(not(windows), allow(dead_code))]
    Clear { mouse: bool },
}

const KB: u8 = 0;
const MOUSE: u8 = 1;
const PREVIEW: u8 = 2;

#[derive(Clone, Copy)]
struct Play {
    source: u8, // KB, MOUSE or PREVIEW: which pack the clip came from
    clip: u16,
    speed: f32,
    gain: f32,
}

#[derive(Clone, Copy)]
struct Voice {
    play: Play,
    pos: u64, // frame position, 32.32 fixed point
}

fn mouse_volume() -> u32 {
    match MOUSE_VOLUME.load(Ordering::Relaxed) {
        SAME_AS_KEYBOARD => VOLUME.load(Ordering::Relaxed),
        v => v,
    }
}

struct Mixer {
    kb: Option<Arc<Pack>>,
    mouse: Option<Arc<Pack>>,
    preview: Option<Arc<Pack>>,
    incoming: Receiver<Play>,
    voices: [Option<Voice>; VOICES],
    out_rate: u32,
    out_channels: usize,
}

impl Mixer {
    /// Runs on the audio thread: no locks, no allocation.
    fn fill<T: SizedSample + FromSample<f32>>(&mut self, out: &mut [T]) {
        while let Ok(play) = self.incoming.try_recv() {
            // Use a free voice, else replace the one that has played longest.
            let slot = self
                .voices
                .iter()
                .position(Option::is_none)
                .unwrap_or_else(|| {
                    (0..VOICES)
                        .max_by_key(|&i| self.voices[i].map_or(0, |v| v.pos))
                        .unwrap_or(0)
                });
            self.voices[slot] = Some(Voice { play, pos: 0 });
        }
        let kb_gain = VOLUME.load(Ordering::Relaxed) as f32 / 100.0;
        let mouse_gain = mouse_volume() as f32 / 100.0;
        for frame in out.chunks_mut(self.out_channels) {
            let (mut left, mut right) = (0f32, 0f32);
            for slot in &mut self.voices {
                let Some(v) = slot else { continue };
                let (pack, volume) = match v.play.source {
                    MOUSE => (&self.mouse, mouse_gain),
                    PREVIEW => (&self.preview, kb_gain),
                    _ => (&self.kb, kb_gain),
                };
                let Some(pack) = pack else {
                    *slot = None;
                    continue;
                };
                let Some(clip) = pack.clips.get(v.play.clip as usize) else {
                    *slot = None;
                    continue;
                };
                let ch = clip.channels as usize;
                let frames = clip.data.len() / ch;
                let i = (v.pos >> 32) as usize;
                if i >= frames {
                    *slot = None;
                    continue;
                }
                let t = (v.pos as u32) as f32 / 4294967296.0;
                let next = (i + 1).min(frames - 1);
                let at = |f: usize, c: usize| clip.data[f * ch + c] as f32;
                let l = at(i, 0) + (at(next, 0) - at(i, 0)) * t;
                let r = if ch == 2 {
                    at(i, 1) + (at(next, 1) - at(i, 1)) * t
                } else {
                    l
                };
                let g = volume * v.play.gain;
                left += l * g;
                right += r * g;
                let step = ((clip.rate as u64) << 32) / self.out_rate as u64;
                v.pos += if v.play.speed == 1.0 {
                    step
                } else {
                    (step as f64 * v.play.speed as f64) as u64
                };
            }
            const SCALE: f32 = 1.0 / 32768.0;
            let (l, r) = (
                (left * SCALE).clamp(-1.0, 1.0),
                (right * SCALE).clamp(-1.0, 1.0),
            );
            if frame.len() == 1 {
                frame[0] = T::from_sample((l + r) * 0.5);
            } else {
                for (c, s) in frame.iter_mut().enumerate() {
                    *s = T::from_sample(match c {
                        0 => l,
                        1 => r,
                        _ => 0.0,
                    });
                }
            }
        }
    }
}

struct Output {
    stream: cpal::Stream,
    play: SyncSender<Play>,
    broken: Arc<AtomicBool>,
    paused: bool,
}

fn open(
    kb: Option<Arc<Pack>>,
    mouse: Option<Arc<Pack>>,
    preview: Option<Arc<Pack>>,
) -> Result<Output, String> {
    let device = cpal::default_host()
        .default_output_device()
        .ok_or("no audio output device")?;
    let supported = device.default_output_config().map_err(|e| e.to_string())?;
    let config = supported.config();
    let (play, incoming) = mpsc::sync_channel(64);
    let broken = Arc::new(AtomicBool::new(false));
    let mixer = Mixer {
        kb,
        mouse,
        preview,
        incoming,
        voices: [None; VOICES],
        out_rate: config.sample_rate.0,
        out_channels: config.channels as usize,
    };
    fn build<T: SizedSample + FromSample<f32>>(
        device: &cpal::Device,
        config: &cpal::StreamConfig,
        mut mixer: Mixer,
        broken: Arc<AtomicBool>,
    ) -> Result<cpal::Stream, String> {
        device
            .build_output_stream(
                config,
                move |out: &mut [T], _: &cpal::OutputCallbackInfo| mixer.fill(out),
                move |_| broken.store(true, Ordering::Relaxed),
                None,
            )
            .map_err(|e| e.to_string())
    }
    use cpal::SampleFormat as F;
    let stream = match supported.sample_format() {
        F::F32 => build::<f32>(&device, &config, mixer, broken.clone()),
        F::I16 => build::<i16>(&device, &config, mixer, broken.clone()),
        F::U16 => build::<u16>(&device, &config, mixer, broken.clone()),
        F::I32 => build::<i32>(&device, &config, mixer, broken.clone()),
        other => Err(format!("unsupported sample format {other}")),
    }?;
    Ok(Output {
        stream,
        play,
        broken,
        paused: false,
    })
}

fn longest(packs: [&Option<Arc<Pack>>; 3]) -> Duration {
    packs
        .into_iter()
        .flatten()
        .flat_map(|p| p.clips.iter())
        .map(|c| Duration::from_secs_f64(c.data.len() as f64 / c.channels as f64 / c.rate as f64))
        .max()
        .unwrap_or_default()
}

/// Sends one sound to the stream, opening or restarting it as needed.
fn play(
    output: &mut Option<Output>,
    packs: [&Option<Arc<Pack>>; 3],
    sound: Play,
) {
    if output
        .as_ref()
        .is_some_and(|o| o.broken.load(Ordering::Relaxed))
    {
        *output = None;
    }
    if output.is_none() {
        match open(packs[0].clone(), packs[1].clone(), packs[2].clone()) {
            Ok(o) => *output = Some(o),
            Err(e) => eprintln!("audio: {e}"),
        }
    }
    if let Some(o) = output {
        let _ = o.play.try_send(sound);
        if o.stream.play().is_err() {
            *output = None;
        } else {
            o.paused = false;
        }
    }
}

fn run(inbox: Receiver<Msg>) {
    let mut kb: Option<Arc<Pack>> = None;
    let mut mouse_pack: Option<Arc<Pack>> = None;
    let mut preview: Option<Arc<Pack>> = None;
    let mut output: Option<Output> = None;
    let mut random = 0x2545_F491u32;
    let mut tail = Duration::ZERO; // longest clip in any pack
    loop {
        // With no stream open this blocks until a key arrives.
        let wait = output.as_ref().map(|o| {
            if o.paused {
                CLOSE_AFTER
            } else {
                tail + PAUSE_AFTER
            }
        });
        let msg = match wait {
            None => inbox.recv().map_err(|_| RecvTimeoutError::Disconnected),
            Some(d) => inbox.recv_timeout(d),
        };
        match msg {
            Ok(Msg::LoadKb(new)) => {
                output = None;
                kb = Some(new);
                tail = longest([&kb, &mouse_pack, &preview]);
            }
            Ok(Msg::LoadMouse(new)) => {
                output = None;
                mouse_pack = Some(new);
                tail = longest([&kb, &mouse_pack, &preview]);
            }
            Ok(Msg::Clear { mouse }) => {
                output = None;
                if mouse {
                    mouse_pack = None;
                } else {
                    kb = None;
                }
                tail = longest([&kb, &mouse_pack, &preview]);
            }
            Ok(Msg::Preview(new)) => {
                // "A" for a keyboard pack, the left button for a mouse pack.
                let key = if new.defines_keyboard() {
                    30
                } else {
                    keys::MOUSE_LEFT
                };
                let Some(clip) = new.pick(key, true, 0) else {
                    continue;
                };
                output = None;
                preview = Some(new);
                tail = longest([&kb, &mouse_pack, &preview]);
                let sound = Play {
                    source: PREVIEW,
                    clip,
                    speed: 1.0,
                    gain: 1.0,
                };
                play(&mut output, [&kb, &mouse_pack, &preview], sound);
            }
            Ok(Msg::Key { key, pressed }) => {
                if kb.is_none() && mouse_pack.is_none() {
                    continue;
                }
                random ^= random << 13;
                random ^= random >> 17;
                random ^= random << 5;
                let speed = if PITCH_VARIATION.load(Ordering::Relaxed) {
                    0.96 + ((random >> 8) % 81) as f32 / 1000.0
                } else {
                    1.0
                };
                // Mouse slots prefer the mouse pack, keys the keyboard
                // pack; either falls back to the other pack's definitions.
                let picked = if key >= keys::MOUSE_LEFT {
                    mouse_pack
                        .as_ref()
                        .and_then(|p| p.pick(key, pressed, random as usize))
                        .map(|c| (true, c))
                        .or_else(|| {
                            kb.as_ref()
                                .and_then(|p| p.pick(key, pressed, random as usize))
                                .map(|c| (false, c))
                        })
                } else {
                    kb.as_ref()
                        .and_then(|p| p.pick(key, pressed, random as usize))
                        .map(|c| (false, c))
                        .or_else(|| {
                            mouse_pack
                                .as_ref()
                                .and_then(|p| p.pick(key, pressed, random as usize))
                                .map(|c| (true, c))
                        })
                };
                let mut gain = 1.0;
                let mut speed = speed;
                let picked = picked.or_else(|| {
                    // No release sound in the pack: a soft, higher press.
                    if pressed || key >= keys::MOUSE_LEFT || !SYNTH_RELEASE.load(Ordering::Relaxed)
                    {
                        return None;
                    }
                    gain = 0.35;
                    speed *= 1.15;
                    kb.as_ref()
                        .and_then(|p| p.pick(key, true, random as usize))
                        .map(|c| (false, c))
                });
                let Some((is_mouse, clip)) = picked else {
                    continue;
                };
                let sound = Play {
                    source: if is_mouse { MOUSE } else { KB },
                    clip,
                    speed,
                    gain,
                };
                play(&mut output, [&kb, &mouse_pack, &preview], sound);
            }
            Err(RecvTimeoutError::Timeout) => match &mut output {
                // Some drivers cannot pause; close the stream for those.
                Some(o) if !o.paused && o.stream.pause().is_ok() => o.paused = true,
                _ => output = None,
            },
            Err(RecvTimeoutError::Disconnected) => return,
        }
    }
}

pub fn start() -> Sender<Msg> {
    let (tx, rx) = mpsc::channel();
    std::thread::Builder::new()
        .name("audio".into())
        .stack_size(256 * 1024)
        .spawn(move || run(rx))
        .expect("cannot start the audio thread");
    tx
}
