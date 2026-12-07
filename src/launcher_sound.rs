//! Original local launcher cues. Audio never blocks the event loop.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Cue {
    Startup,
    Game,
    Installed,
}

const HZ: f32 = 22_050.0;
const GAME: &[(f32, f32, f32)] = &[(0.0, 293.66, 0.15), (0.072, 440.0, 0.25)];
const INSTALLED: &[(f32, f32, f32)] = &[(0.0, 392.0, 0.145), (0.075, 523.25, 0.17), (0.145, 659.25, 0.32)];

fn wave(cue: Cue, volume: u8) -> Vec<u8> {
    let gain = f32::from(volume.min(100)) * 0.01;
    if cue == Cue::Startup {
        // Preserve the original opt-in startup chime.
        let mut wav = hex::decode(include_str!("../assets/launcher-chime.hex").trim())
            .expect("invalid embedded launcher chime");
        for bytes in wav[44..].chunks_exact_mut(2) {
            let value = i16::from_le_bytes([bytes[0], bytes[1]]);
            bytes.copy_from_slice(&((f32::from(value) * gain).round() as i16).to_le_bytes());
        }
        return wav;
    }
    let notes = if cue == Cue::Game { GAME } else { INSTALLED };
    let frames = if cue == Cue::Game { 7_100u32 } else { 10_300u32 };
    let mut wav = Vec::with_capacity(44 + frames as usize * 2);
    wav.extend_from_slice(b"RIFF");
    wav.extend_from_slice(&(36 + frames * 2).to_le_bytes());
    wav.extend_from_slice(b"WAVEfmt ");
    wav.extend_from_slice(&16u32.to_le_bytes());
    wav.extend_from_slice(&1u16.to_le_bytes()); // integer PCM
    wav.extend_from_slice(&1u16.to_le_bytes()); // mono
    wav.extend_from_slice(&(HZ as u32).to_le_bytes());
    wav.extend_from_slice(&(HZ as u32 * 2).to_le_bytes());
    wav.extend_from_slice(&2u16.to_le_bytes());
    wav.extend_from_slice(&16u16.to_le_bytes());
    wav.extend_from_slice(b"data");
    wav.extend_from_slice(&(frames * 2).to_le_bytes());
    for i in 0..frames {
        let t = i as f32 / HZ;
        let mut signal = 0.0;
        for &(onset, hz, length) in notes {
            let age = t - onset;
            if (0.0..length).contains(&age) {
                // Smooth attack, soft overtones and full decay before the end.
                let attack = (age / 0.018).min(1.0);
                let decay = (1.0 - age / length).powi(2);
                let phase = age * hz * std::f32::consts::TAU;
                signal += attack * decay * (phase.sin() + 0.18 * (phase * 2.0).sin()) * 0.24;
            }
        }
        wav.extend_from_slice(&((signal * gain * 32767.0).round() as i16).to_le_bytes());
    }
    wav
}

pub fn play(cue: Cue, volume: u8, quiet: bool) {
    use std::sync::atomic::{AtomicBool, Ordering};
    static PLAYING: AtomicBool = AtomicBool::new(false);
    if quiet || volume == 0 || PLAYING.swap(true, Ordering::AcqRel) {
        return;
    }
    if std::thread::Builder::new()
        .name("launcher-cue".into())
        .spawn(move || {
            struct Reset;
            impl Drop for Reset {
                fn drop(&mut self) { PLAYING.store(false, Ordering::Release); }
            }
            let _reset = Reset;
            play_wave(&wave(cue, volume));
        })
        .is_err()
    {
        PLAYING.store(false, Ordering::Release);
    }
}

#[cfg(target_os = "windows")]
fn play_wave(wav: &[u8]) {
    use std::ffi::c_void;
    #[link(name = "winmm")]
    unsafe extern "system" {
        fn PlaySoundW(sound: *const u16, module: *mut c_void, flags: u32) -> i32;
    }
    // Synchronous memory playback owns the WAV until the system has consumed it.
    // Use aligned storage for the Windows API pointer.
    let words = wav.chunks_exact(2).map(|b| u16::from_le_bytes([b[0], b[1]])).collect::<Vec<_>>();
    unsafe { PlaySoundW(words.as_ptr(), std::ptr::null_mut(), 0x0002 | 0x0004); }
}

#[cfg(target_os = "linux")]
fn play_wave(wav: &[u8]) {
    use std::{io::Write, process::{Command, Stdio}, time::{Duration, Instant}};
    let Ok(mut clip) = tempfile::Builder::new().suffix(".wav").tempfile() else { return };
    if clip.write_all(wav).is_err() { return; }
    for (player, args) in [
        ("pw-play", &[][..]),
        ("paplay", &[][..]),
        ("aplay", &["-q"][..]),
        ("ffplay", &["-autoexit", "-nodisp", "-loglevel", "quiet"][..]),
    ] {
        let Ok(mut child) = Command::new(player).args(args).arg(clip.path())
            .stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn() else { continue };
        let start = Instant::now();
        loop {
            match child.try_wait() {
                Ok(Some(status)) if status.success() => return,
                Ok(Some(_)) => break,
                Ok(None) if start.elapsed() < Duration::from_secs(2) => std::thread::sleep(Duration::from_millis(20)),
                _ => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn peak(wav: &[u8]) -> u16 {
        wav[44..].chunks_exact(2).map(|b| i16::from_le_bytes([b[0], b[1]]).unsigned_abs()).max().unwrap_or(0)
    }
    #[test]
    fn each_cue_is_a_small_distinct_pcm_wav() {
        let clips = [Cue::Startup, Cue::Game, Cue::Installed].map(|cue| wave(cue, 100));
        for wav in &clips {
            assert_eq!(&wav[0..4], b"RIFF");
            assert_eq!(&wav[8..12], b"WAVE");
            assert_eq!(&wav[36..40], b"data");
            assert!((1000..64 * 1024).contains(&wav.len()));
            assert_eq!(u32::from_le_bytes(wav[4..8].try_into().unwrap()) as usize + 8, wav.len());
            assert_eq!(u32::from_le_bytes(wav[40..44].try_into().unwrap()) as usize + 44, wav.len());
            assert!(peak(wav) > 0);
        }
        assert_ne!(clips[1], clips[2]);
    }
    #[test]
    fn volume_changes_samples_and_zero_is_silent() {
        for cue in [Cue::Startup, Cue::Game, Cue::Installed] {
            let full = peak(&wave(cue, 100));
            assert!(peak(&wave(cue, 50)).abs_diff(full / 2) <= 1);
            assert_eq!(peak(&wave(cue, 0)), 0);
        }
    }
}
