//! Optional original startup chime, kept out of the render and event loop.

// Original PCM clip is text-encoded so it can be checked into the source tree.
fn chime() -> &'static [u8] {
    static PCM: std::sync::OnceLock<Vec<u8>> = std::sync::OnceLock::new();
    PCM.get_or_init(|| hex::decode(include_str!("../assets/launcher-chime.hex").trim())
        .expect("invalid embedded launcher chime"))
}

pub fn play() {
    #[cfg(target_os = "windows")]
    {
        use std::ffi::c_void;
        #[link(name = "winmm")]
        unsafe extern "system" {
            fn PlaySoundW(sound: *const u16, module: *mut c_void, flags: u32) -> i32;
        }
        const SND_ASYNC: u32 = 0x0001;
        const SND_NODEFAULT: u32 = 0x0002;
        const SND_MEMORY: u32 = 0x0004;
        // PlaySoundW treats the pointer as WAV bytes, not UTF-16, in memory mode.
        // The embedded clip has static lifetime, including asynchronous playback.
        unsafe {
            PlaySoundW(
                chime().as_ptr().cast(),
                std::ptr::null_mut(),
                SND_ASYNC | SND_NODEFAULT | SND_MEMORY,
            );
        }
    }
    #[cfg(target_os = "linux")]
    {
        use std::sync::atomic::{AtomicBool, Ordering};
        static PLAYING: AtomicBool = AtomicBool::new(false);
        if PLAYING.swap(true, Ordering::Acquire) {
            return;
        }
        if std::thread::Builder::new()
            .name("launcher-chime".into())
            .spawn(|| {
                play_linux();
                PLAYING.store(false, Ordering::Release);
            })
            .is_err()
        {
            PLAYING.store(false, Ordering::Release);
        }
    }
}

#[cfg(target_os = "linux")]
fn play_linux() {
    use std::io::Write;
    use std::process::{Command, Stdio};
    let Ok(mut clip) = tempfile::Builder::new().suffix(".wav").tempfile() else {
        return;
    };
    if clip.write_all(chime()).is_err() {
        return;
    }
    for (player, args) in [
        ("pw-play", &[][..]),
        ("paplay", &[][..]),
        ("aplay", &["-q"][..]),
        (
            "ffplay",
            &["-autoexit", "-nodisp", "-loglevel", "quiet"][..],
        ),
    ] {
        if Command::new(player)
            .args(args)
            .arg(clip.path())
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|status| status.success())
        {
            break;
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn embedded_sound_is_a_small_wav() {
        let wav = super::chime();
        assert_eq!(&wav[..4], b"RIFF");
        assert_eq!(&wav[8..12], b"WAVE");
        assert!((1000..64 * 1024).contains(&wav.len()));
        assert_eq!(
            u32::from_le_bytes(wav[4..8].try_into().unwrap()) as usize + 8,
            wav.len()
        );
    }
}
