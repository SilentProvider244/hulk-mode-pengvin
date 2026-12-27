//! The Hulk's sounds: Riptide's CC0 recordings (`sounds/`), built into the library and played by
//! PengVIn's clip channels from a thread of their own, so a frame never waits for the mixer.
use crate::host;
use std::sync::{Mutex, mpsc};
use std::thread::JoinHandle;

/// Riptide mixes them for this much room on the output, so several at once don't clip.
const ROOM: f32 = 0.62;
/// Each sound that already plays makes a new one a little quieter.
const TOGETHER: f32 = 0.6;
const SLOTS: u32 = 8;

macro_rules! takes { ($($f:literal),*) => { &[$(include_bytes!(concat!("../sounds/", $f, ".wav")) as &[u8]),*] } }

/// By `flightsound::Sound` (riptide/kerosene.h). The Hulk never plays Crash and Glass.
const TAKES: [&[&[u8]]; 12] = [
    takes!("whoosh1", "whoosh2", "whoosh3"),
    takes!("takeoff"),
    takes!("land1", "land2", "land3"),
    takes!("wall1", "wall2"),
    takes!("step1", "step2"),
    takes!("punch1", "punch2", "punch3", "punch4"),
    takes!("car1", "car2", "car3"),
    &[],
    &[],
    takes!("clap1", "clap2"),
    takes!("blast1", "blast2"),
    takes!("boom1", "boom2"),
];

struct Clip {
    rate: u32,
    channels: u16,
    samples: Vec<f32>,
}

/// The samples of a 16-bit PCM .wav: its `data` chunk and nothing after it.
fn decode(wav: &[u8]) -> Option<Clip> {
    if wav.get(..4)? != b"RIFF" || wav.get(8..12)? != b"WAVE" {
        return None;
    }
    let (mut at, mut format) = (12, None);
    loop {
        let len = u32::from_le_bytes(wav.get(at + 4..at + 8)?.try_into().ok()?) as usize;
        let body = &wav[at + 8..wav.len().min(at + 8 + len)];
        match wav.get(at..at + 4)? {
            b"fmt " => {
                let word = |i: usize| Some(u16::from_le_bytes(body.get(i..i + 2)?.try_into().ok()?));
                let rate = u32::from_le_bytes(body.get(4..8)?.try_into().ok()?);
                if word(14)? != 16 {
                    return None;
                }
                format = Some((word(2)?, rate));
            }
            b"data" => {
                let (channels, rate) = format?;
                let whole = 2 * usize::from(channels);
                let samples = body[..body.len() / whole * whole]
                    .chunks_exact(2)
                    .map(|b| f32::from(i16::from_le_bytes([b[0], b[1]])) / 32768.0)
                    .collect();
                return Some(Clip { rate, channels, samples });
            }
            _ => {}
        }
        at += 8 + len + (len & 1);
    }
}

struct Ask {
    which: usize,
    volume: f32,
    rate: f32,
}

static PLAYER: Mutex<Option<(mpsc::Sender<Ask>, JoinHandle<()>)>> = Mutex::new(None);

fn run(asks: mpsc::Receiver<Ask>) {
    let Some(h) = host::host() else { return };
    let audio = h.audio();
    if audio.raw().ctx == 0 {
        return;
    }
    let clips: Vec<Vec<Clip>> =
        TAKES.iter().map(|takes| takes.iter().filter_map(|w| decode(w)).collect()).collect();
    let mut next = [0usize; TAKES.len()];
    for ask in asks {
        let Some(takes) = clips.get(ask.which).filter(|t| !t.is_empty()) else { continue };
        let playing = (0..SLOTS).filter(|&s| audio.is_clip_playing(s)).count();
        let Some(slot) = (0..SLOTS).find(|&s| !audio.is_clip_playing(s)) else { continue };
        let clip = &takes[next[ask.which] % takes.len()];
        next[ask.which] += 1;
        let gain = ask.volume.clamp(0.0, 1.0) * ROOM / (1.0 + TOGETHER * playing as f32);
        // The pitch is the playback rate, as XAudio2's frequency ratio is.
        let rate = (clip.rate as f32 * ask.rate.clamp(0.25, 4.0)) as u32;
        audio.play_pcm(slot, rate, clip.channels, &clip.samples, gain);
    }
    for slot in 0..SLOTS {
        audio.stop_clip(slot);
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn hulk_sound(which: i32, volume: f32, rate: f32) {
    host::guarded((), || {
        let Ok(which) = usize::try_from(which) else { return };
        if !(volume > 0.01 && rate.is_finite()) {
            return;
        }
        let mut player = host::lock(&PLAYER);
        if player.is_none() {
            let (send, asks) = mpsc::channel();
            let Ok(thread) = std::thread::Builder::new().name("hulk-sound".into()).spawn(move || run(asks)) else {
                return;
            };
            *player = Some((send, thread));
        }
        if let Some((send, _)) = player.as_ref() {
            // The thread is gone without an audio device: silence then.
            let _ = send.send(Ask { which, volume, rate });
        }
    });
}

/// The thread ends before the library can go.
pub fn shutdown() {
    let player = host::lock(&PLAYER).take();
    if let Some((send, thread)) = player {
        drop(send);
        let _ = thread.join();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_sound_is_a_clip_the_host_takes() {
        for (which, takes) in TAKES.iter().enumerate() {
            for (i, wav) in takes.iter().enumerate() {
                let c = decode(wav).unwrap_or_else(|| panic!("sound {which} take {i}"));
                assert_eq!(c.rate, 48000, "sound {which} take {i}");
                assert!((1..=2).contains(&c.channels));
                assert!(c.samples.len() > 4000 && c.samples.len().is_multiple_of(c.channels.into()));
                assert!(c.samples.iter().any(|s| s.abs() > 0.05), "sound {which} take {i} is silent");
            }
        }
    }

    #[test]
    fn a_broken_file_is_refused() {
        assert!(decode(b"").is_none());
        assert!(decode(b"RIFF\0\0\0\0WAVEdata\x10\0\0\0").is_none());
        assert!(decode(b"RIFF\0\0\0\0WAVEfmt \xff\xff\xff\xff").is_none());
    }
}
