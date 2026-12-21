//! Reads a Mechvibes sound pack straight from its .zip.
//!
//! Only the audio that some key actually plays is kept, as 16-bit PCM.

use crate::keys::{self, SLOTS};
use serde_json::Value;
use std::collections::HashMap;
use std::fs::File;
use std::io::{Cursor, Read};
use std::path::Path;
use symphonia::core::{
    audio::SampleBuffer, codecs::DecoderOptions, errors::Error as SymError, formats::FormatOptions,
    io::MediaSourceStream, meta::MetadataOptions, probe::Hint,
};

const MAX_ENTRY: u64 = 64 * 1024 * 1024;
const MAX_CLIP_SECONDS: usize = 10;
const MAX_TOTAL_SAMPLES: usize = 32 * 1024 * 1024; // 64 MB of PCM

type Result<T> = std::result::Result<T, String>;

/// Entries of one .wav in the zip: its source index and, when it is a ranged
/// source, the span in milliseconds.
type SourcesByFile<'a> = HashMap<&'a str, Vec<(u16, Option<(u64, u64)>)>>;
type Zip = zip::ZipArchive<File>;

pub struct Clip {
    pub rate: u32,
    pub channels: u16,
    pub data: Vec<i16>,
}

pub struct Pack {
    pub name: String,
    pub clips: Vec<Clip>,
    /// Per key: the clips to choose from on press and on release.
    down: Vec<Vec<u16>>,
    up: Vec<Vec<u16>>,
}

impl Pack {
    pub fn pick(&self, key: u8, pressed: bool, random: usize) -> Option<u16> {
        let table = if pressed { &self.down } else { &self.up };
        let mut list = &table[key as usize];
        // A key the pack does not define sounds like "A" — but mouse buttons
        // stay silent unless the pack defines them (mouse packs are separate).
        if list.is_empty() && pressed && key < keys::MOUSE_LEFT {
            list = &table[30];
        }
        (!list.is_empty()).then(|| list[random % list.len()])
    }

    #[cfg_attr(windows, allow(dead_code))]
    pub fn pcm_bytes(&self) -> usize {
        self.clips.iter().map(|c| c.data.len() * 2).sum()
    }

    #[cfg_attr(windows, allow(dead_code))]
    pub fn defined_keys(&self) -> usize {
        self.down.iter().filter(|l| !l.is_empty()).count()
    }

    pub fn defines_keyboard(&self) -> bool {
        let end = keys::MOUSE_LEFT as usize;
        self.down[..end]
            .iter()
            .chain(&self.up[..end])
            .any(|l| !l.is_empty())
    }

    pub fn defines_mouse(&self) -> bool {
        let range = keys::MOUSE_LEFT as usize..=keys::MOUSE_WHEEL_DOWN as usize;
        self.down[range.clone()]
            .iter()
            .chain(&self.up[range])
            .any(|l| !l.is_empty())
    }
}

/// A piece of an audio file: the whole file, or start..end in milliseconds.
#[derive(Clone, PartialEq, Eq, Hash)]
struct Source {
    file: String,
    range: Option<(u64, u64)>, // microseconds
}

#[derive(Default)]
struct Plan {
    sources: Vec<Source>,
    seen: HashMap<Source, u16>,
    down: Vec<Vec<u16>>,
    up: Vec<Vec<u16>>,
}

impl Plan {
    fn add(&mut self, key: u8, pressed: bool, source: Source) {
        let next = self.sources.len();
        if next >= u16::MAX as usize {
            return;
        }
        let id = *self.seen.entry(source.clone()).or_insert_with(|| {
            self.sources.push(source);
            next as u16
        });
        let table = if pressed {
            &mut self.down
        } else {
            &mut self.up
        };
        table[key as usize].push(id);
    }
}

fn range_ms(start: f64, end: f64) -> Option<(u64, u64)> {
    if start >= 0.0 && end > start {
        Some(((start * 1000.0) as u64, (end * 1000.0) as u64))
    } else {
        None
    }
}

/// "press_{0-4}.wav" means any of press_0.wav .. press_4.wav.
fn expand(pattern: &str) -> Vec<String> {
    if let (Some(a), Some(b)) = (pattern.find('{'), pattern.find('}')) {
        if a < b {
            if let Some((lo, hi)) = pattern[a + 1..b].split_once('-') {
                if let (Ok(lo), Ok(hi)) = (lo.parse::<u32>(), hi.parse::<u32>()) {
                    if lo <= hi && hi - lo < 64 {
                        return (lo..=hi)
                            .map(|n| format!("{}{}{}", &pattern[..a], n, &pattern[b + 1..]))
                            .collect();
                    }
                }
            }
        }
    }
    vec![pattern.to_string()]
}

fn plan_v1(cfg: &Value, plan: &mut Plan) -> Result<()> {
    let defines = cfg["defines"]
        .as_object()
        .ok_or("config.json has no \"defines\"")?;
    let multi = cfg["key_define_type"].as_str() == Some("multi");
    let version2 = cfg["version"].as_u64() == Some(2);
    let sound = cfg["sound"].as_str().unwrap_or("");

    let mut entries: Vec<_> = defines.iter().collect();
    entries.sort_by_key(|(k, _)| k.parse::<u32>().unwrap_or(u32::MAX));
    // Plain codes first, so Num Lock-off aliases never override a real key.
    entries.sort_by_key(|(k, _)| {
        k.parse::<u32>()
            .is_ok_and(|n| (0xEE00..=0xEEFF).contains(&n))
    });

    for (code, value) in entries {
        let (number, pressed) = match code.strip_suffix("-up") {
            Some(n) => (n, false),
            None => (code.as_str(), !(code.len() > 1 && code.starts_with('0'))),
        };
        let Ok(number) = number.parse::<u32>() else {
            continue;
        };
        let Some(key) = keys::from_iohook(number) else {
            continue;
        };
        let taken = if pressed { &plan.down } else { &plan.up };
        if (0xEE00..=0xEEFF).contains(&number) && !taken[key as usize].is_empty() {
            continue;
        }
        if multi {
            if let Some(file) = value.as_str().filter(|f| !f.is_empty()) {
                for file in expand(file) {
                    plan.add(key, pressed, Source { file, range: None });
                }
            }
        } else if let Some([start, len]) = value.as_array().map(Vec::as_slice) {
            let (start, len) = (start.as_f64().unwrap_or(-1.0), len.as_f64().unwrap_or(0.0));
            if let Some(range) = range_ms(start, start + len) {
                plan.add(
                    key,
                    pressed,
                    Source {
                        file: sound.to_string(),
                        range: Some(range),
                    },
                );
            }
        }
    }

    // Version 2 "multi" packs name a fallback sound for keys they leave out.
    if multi && version2 {
        for (field, pressed) in [("sound", true), ("soundup", false)] {
            let Some(file) = cfg[field].as_str().filter(|f| !f.is_empty()) else {
                continue;
            };
            for key in (1..=88u32).chain([
                3612, 3613, 3637, 3640, 3655, 3657, 3663, 3665, 3666, 3667, 3675, 3676, 57416,
                57419, 57421, 57424,
            ]) {
                let key = keys::from_iohook(key).unwrap();
                let taken = if pressed { &plan.down } else { &plan.up };
                if taken[key as usize].is_empty() {
                    for file in expand(file) {
                        plan.add(key, pressed, Source { file, range: None });
                    }
                }
            }
        }
    }
    Ok(())
}

fn plan_v3(cfg: &Value, plan: &mut Plan) -> Result<()> {
    let defs = cfg["definitions"]
        .as_object()
        .ok_or("config.json has no \"definitions\"")?;
    let shared = cfg["audio_file"].as_str();
    for (name, def) in defs {
        let Some(key) = keys::from_name(name) else {
            continue;
        };
        let own = def["audio_file"].as_str();
        let Some(file) = own.or(shared) else { continue };
        let file = file.to_string();
        match def["timing"].as_array() {
            Some(timing) => {
                for (i, pair) in timing.iter().take(2).enumerate() {
                    let (Some(s), Some(e)) = (pair[0].as_f64(), pair[1].as_f64()) else {
                        continue;
                    };
                    if let Some(range) = range_ms(s, e) {
                        plan.add(
                            key,
                            i == 0,
                            Source {
                                file: file.clone(),
                                range: Some(range),
                            },
                        );
                    }
                }
            }
            None => plan.add(key, true, Source { file, range: None }),
        }
    }
    Ok(())
}

fn normalise(path: &str) -> String {
    path.replace('\\', "/")
        .trim_start_matches("./")
        .to_lowercase()
}

/// Finds a file named by the config: next to config.json, else by file name.
fn find_entry(names: &[String], dir: &str, file: &str) -> Option<usize> {
    let file = normalise(file);
    let full = format!("{dir}{file}");
    let base = file.rsplit('/').next()?;
    names.iter().position(|n| *n == full).or_else(|| {
        names.iter().position(|n| {
            n.strip_prefix(dir)
                .is_some_and(|r| r.rsplit('/').next() == Some(base))
        })
    })
}

fn read_entry(zip: &mut Zip, index: usize) -> Result<Vec<u8>> {
    let entry = zip.by_index(index).map_err(|e| e.to_string())?;
    let mut bytes = Vec::with_capacity(entry.size().min(MAX_ENTRY) as usize);
    entry
        .take(MAX_ENTRY + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| e.to_string())?;
    if bytes.len() as u64 > MAX_ENTRY {
        return Err("a file in the zip is too large".into());
    }
    Ok(bytes)
}

/// Decodes one audio file, copying out only the wanted ranges as it goes, so
/// a long "sprite" file is never held decoded in full.
fn decode(
    bytes: Vec<u8>,
    file: &str,
    wanted: &[(u16, Option<(u64, u64)>)],
    out: &mut [Option<Clip>],
    total: &mut usize,
) -> Result<()> {
    let mut hint = Hint::new();
    if let Some(ext) = Path::new(file).extension().and_then(|e| e.to_str()) {
        hint.with_extension(&ext.to_lowercase());
    }
    let stream = MediaSourceStream::new(Box::new(Cursor::new(bytes)), Default::default());
    let options = FormatOptions {
        enable_gapless: true,
        ..Default::default()
    };
    let mut format = symphonia::default::get_probe()
        .format(&hint, stream, &options, &MetadataOptions::default())
        .map_err(|e| format!("{file}: unsupported audio ({e})"))?
        .format;
    let track = format
        .default_track()
        .ok_or_else(|| format!("{file}: no audio track"))?;
    let id = track.id;
    let mut decoder = symphonia::default::get_codecs()
        .make(&track.codec_params, &DecoderOptions::default())
        .map_err(|e| format!("{file}: unsupported codec ({e})"))?;

    let mut clips: Vec<Vec<i16>> = wanted.iter().map(|_| Vec::new()).collect();
    let (mut rate, mut channels, mut position) = (0u32, 0usize, 0u64);
    let mut buffer: Option<SampleBuffer<i16>> = None;
    loop {
        let packet = match format.next_packet() {
            Ok(p) => p,
            Err(SymError::IoError(_)) => break, // end of file
            Err(e) => return Err(format!("{file}: {e}")),
        };
        if packet.track_id() != id {
            continue;
        }
        let audio = match decoder.decode(&packet) {
            Ok(a) => a,
            Err(SymError::DecodeError(_)) => continue,
            Err(e) => return Err(format!("{file}: {e}")),
        };
        let spec = *audio.spec();
        rate = spec.rate;
        channels = spec.channels.count();
        let needed = audio.capacity() * channels;
        if buffer.as_ref().is_none_or(|b| b.capacity() < needed) {
            buffer = Some(SampleBuffer::new(audio.capacity() as u64, spec));
        }
        let buffer = buffer.as_mut().unwrap();
        buffer.copy_interleaved_ref(audio);
        let samples = buffer.samples();
        let frames = (samples.len() / channels) as u64;
        let keep = channels.min(2);
        for (clip, (_, range)) in clips.iter_mut().zip(wanted) {
            let at = |us: u64| (us as u128 * rate as u128 / 1_000_000) as u64;
            let (start, end) = range.map_or((0, u64::MAX), |(s, e)| (at(s), at(e)));
            let end = end.min(start.saturating_add(rate as u64 * MAX_CLIP_SECONDS as u64));
            let from = start.max(position);
            let to = end.min(position + frames);
            for f in from..to.max(from) {
                let i = (f - position) as usize * channels;
                clip.extend_from_slice(&samples[i..i + keep]);
                *total += keep;
            }
        }
        if *total > MAX_TOTAL_SAMPLES {
            return Err("this pack holds too much audio".into());
        }
        position += frames;
    }

    for (mut data, (clip_id, _)) in clips.into_iter().zip(wanted) {
        if data.is_empty() {
            continue;
        }
        let mut kept = channels.min(2) as u16;
        // Stereo with two identical channels is really mono: halve it.
        if kept == 2 && data.as_chunks::<2>().0.iter().all(|p| p[0] == p[1]) {
            data = data.iter().step_by(2).copied().collect();
            kept = 1;
        }
        data.shrink_to_fit();
        out[*clip_id as usize] = Some(Clip {
            rate,
            channels: kept,
            data,
        });
    }
    Ok(())
}

/// A pack's zip with its config read and planned, before any audio is decoded.
struct Opened {
    zip: Zip,
    names: Vec<String>,
    dir: String,
    cfg: Value,
    plan: Plan,
}

/// Whether a pack defines keyboard keys and whether it defines mouse
/// buttons, from its config alone (no audio is decoded).
#[cfg_attr(not(windows), allow(dead_code))]
pub fn kinds(path: &Path) -> Result<(bool, bool)> {
    let plan = open(path)?.plan;
    let any = |range: std::ops::Range<usize>| {
        plan.down[range.clone()]
            .iter()
            .chain(&plan.up[range])
            .any(|l| !l.is_empty())
    };
    let mouse_start = keys::MOUSE_LEFT as usize;
    Ok((
        any(0..mouse_start),
        any(mouse_start..keys::MOUSE_WHEEL_DOWN as usize + 1),
    ))
}

pub fn load(path: &Path) -> Result<Pack> {
    finish(open(path)?)
}

fn open(path: &Path) -> Result<Opened> {
    let file = File::open(path).map_err(|e| format!("cannot open {}: {e}", path.display()))?;
    let mut zip = zip::ZipArchive::new(file).map_err(|e| format!("not a valid zip: {e}"))?;
    let names: Vec<String> = (0..zip.len())
        .map(|i| {
            zip.by_index_raw(i)
                .map(|f| normalise(f.name()))
                .unwrap_or_default()
        })
        .collect();

    let (config_index, config_name) = names
        .iter()
        .enumerate()
        .filter(|(_, n)| {
            (n.as_str() == "config.json" || n.ends_with("/config.json"))
                && !n.starts_with("__macosx")
        })
        .min_by_key(|(_, n)| n.matches('/').count())
        .ok_or("no config.json in this zip")?;
    let dir = config_name[..config_name.len() - "config.json".len()].to_string();
    let text = read_entry(&mut zip, config_index)?;
    let text = text.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&text);
    let cfg: Value = serde_json::from_slice(text).map_err(|e| format!("bad config.json: {e}"))?;

    let mut plan = Plan {
        down: vec![Vec::new(); SLOTS],
        up: vec![Vec::new(); SLOTS],
        ..Default::default()
    };
    if cfg.get("definitions").is_some() {
        plan_v3(&cfg, &mut plan)?;
    } else {
        plan_v1(&cfg, &mut plan)?;
    }
    Ok(Opened {
        zip,
        names,
        dir,
        cfg,
        plan,
    })
}

/// Decodes the planned audio and builds the pack.
fn finish(opened: Opened) -> Result<Pack> {
    let Opened {
        mut zip,
        names,
        dir,
        cfg,
        plan,
    } = opened;
    let mut by_file: SourcesByFile = HashMap::new();
    for (i, s) in plan.sources.iter().enumerate() {
        by_file
            .entry(&s.file)
            .or_default()
            .push((i as u16, s.range));
    }
    let mut decoded: Vec<Option<Clip>> = plan.sources.iter().map(|_| None).collect();
    let mut total = 0;
    let mut problem = None;
    for (file, wanted) in &by_file {
        let result = match find_entry(&names, &dir, file) {
            Some(i) => read_entry(&mut zip, i)
                .and_then(|b| decode(b, file, wanted, &mut decoded, &mut total)),
            None => Err(format!("{file} is missing from the zip")),
        };
        // One bad file only silences its keys.
        if let Err(e) = result {
            problem = Some(e);
        }
    }

    // Drop clips that failed to load and renumber the rest.
    let mut clips = Vec::new();
    let renumber: Vec<Option<u16>> = decoded
        .into_iter()
        .map(|c| {
            c.map(|c| {
                clips.push(c);
                (clips.len() - 1) as u16
            })
        })
        .collect();
    if clips.is_empty() {
        return Err(problem.unwrap_or_else(|| "this pack defines no keyboard sounds".into()));
    }
    let fix = |t: Vec<Vec<u16>>| -> Vec<Vec<u16>> {
        t.into_iter()
            .map(|l| l.into_iter().filter_map(|i| renumber[i as usize]).collect())
            .collect()
    };
    let name = cfg["name"].as_str().unwrap_or("sound pack").to_string();
    Ok(Pack {
        name,
        clips,
        down: fix(plan.down),
        up: fix(plan.up),
    })
}
