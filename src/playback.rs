use windows::core::{Error, Result, GUID, PCWSTR};
use windows::Win32::Foundation::{E_FAIL, HGLOBAL};
use windows::Win32::Media::Audio::WAVEFORMATEX;
use windows::Win32::Media::Speech::{
    ISpStream, ISpVoice, SpStream, SPF_ASYNC, SPF_IS_NOT_XML, SPF_IS_XML, SPF_PURGEBEFORESPEAK,
    SPVOICESTATUS,
};
use windows::Win32::System::Com::StructuredStorage::CreateStreamOnHGlobal;
use windows::Win32::System::Com::{CoCreateInstance, IStream, CLSCTX_ALL, STREAM_SEEK_SET};

use crate::text;

const WAVE_FORMAT: GUID = GUID::from_u128(0xc31adbae_527f_4ff5_a230_f62bb61ff70c);
const SAMPLE_RATE: u32 = 24_000;
const BYTES_PER_SAMPLE: u16 = 2;
const TAIL_MILLISECONDS: u32 = 2_000;
const TAIL_BYTES: usize =
    (SAMPLE_RATE * BYTES_PER_SAMPLE as u32 * TAIL_MILLISECONDS / 1_000) as usize;

pub(crate) struct Playback {
    // Only Guy needs text to restart a reading after a speed change.
    pub(crate) resume_text: Option<String>,
    speech_stream: u32,
    silence_stream: u32,
    // Keep the queued input stream alive until this playback is replaced.
    _silence: ISpStream,
}

impl Playback {
    pub(crate) fn is_in_tail(&self, status: &SPVOICESTATUS) -> bool {
        status.ulCurrentStream == self.silence_stream
    }

    pub(crate) fn remaining_text(&self, status: &SPVOICESTATUS) -> Option<&str> {
        if self.is_in_tail(status) {
            return None;
        }
        // Before the new stream reaches the device, its first word is pending.
        let position = if status.ulCurrentStream == self.speech_stream {
            status.ulInputWordPos as usize
        } else {
            0
        };
        let remaining = from_utf16_position(self.resume_text.as_deref()?, position);
        (!remaining.trim().is_empty()).then_some(remaining)
    }
}

fn from_utf16_position(text: &str, position: usize) -> &str {
    let mut units = 0;
    for (offset, character) in text.char_indices() {
        if units + character.len_utf16() > position {
            return &text[offset..];
        }
        units += character.len_utf16();
    }
    ""
}

unsafe fn silence_buffer() -> Result<IStream> {
    let bytes = vec![0u8; TAIL_BYTES];
    let memory = CreateStreamOnHGlobal(HGLOBAL::default(), true)?;
    let mut written = 0;
    memory
        .Write(
            bytes.as_ptr().cast(),
            bytes.len() as u32,
            Some(&mut written),
        )
        .ok()?;
    if written as usize != bytes.len() {
        return Err(Error::new(
            E_FAIL,
            "Could not prepare the audio tail.".into(),
        ));
    }
    memory.Seek(0, STREAM_SEEK_SET, None)?;
    Ok(memory)
}

#[derive(Default)]
pub(crate) struct Silence(Option<IStream>);

impl Silence {
    unsafe fn stream(&mut self) -> Result<ISpStream> {
        let buffer = match &mut self.0 {
            Some(buffer) => buffer,
            slot => slot.insert(silence_buffer()?),
        };
        // COM Clone shares just the bytes. Each queued tail needs its own
        // seek pointer, even when the preceding stream is still being purged.
        let input = buffer.Clone()?;
        let format = WAVEFORMATEX {
            wFormatTag: 1, // Uncompressed signed 16-bit PCM.
            nChannels: 1,
            nSamplesPerSec: SAMPLE_RATE,
            nAvgBytesPerSec: SAMPLE_RATE * u32::from(BYTES_PER_SAMPLE),
            nBlockAlign: BYTES_PER_SAMPLE,
            wBitsPerSample: 16,
            cbSize: 0,
        };
        let stream: ISpStream = CoCreateInstance(&SpStream, None, CLSCTX_ALL)?;
        stream.SetBaseStream(&input, &WAVE_FORMAT, &format)?;
        Ok(stream)
    }
}

pub(crate) unsafe fn start(
    engine: &ISpVoice,
    natural: bool,
    processed: &str,
    tail: &mut Silence,
) -> Result<Playback> {
    let silence = tail.stream()?;
    let mode = if natural { SPF_IS_NOT_XML } else { SPF_IS_XML };
    let wide = text::speech_input(processed, natural);
    let mut speech_stream = 0;
    engine.Speak(
        PCWSTR(wide.as_ptr()),
        (SPF_ASYNC.0 | SPF_PURGEBEFORESPEAK.0 | mode.0) as u32,
        Some(&mut speech_stream),
    )?;
    let mut silence_stream = 0;
    // Queue PCM on the SAME voice/output immediately after the text. A sleep or
    // a silence XML tag cannot provide this tail for embedded Narrator voices.
    if let Err(error) = engine.SpeakStream(&silence, SPF_ASYNC.0 as u32, Some(&mut silence_stream))
    {
        let _ = engine.Speak(None, SPF_PURGEBEFORESPEAK.0 as u32, None);
        return Err(error);
    }
    Ok(Playback {
        resume_text: None,
        speech_stream,
        silence_stream,
        _silence: silence,
    })
}

#[cfg(test)]
mod tests {
    use super::from_utf16_position;

    #[test]
    fn queued_tails_have_independent_positions_and_exact_pcm_length() {
        use super::{Silence, TAIL_BYTES};
        use windows::Win32::System::Com::{CoInitialize, STREAM_SEEK_CUR};

        unsafe {
            CoInitialize(None).unwrap();
            let _com = crate::ComGuard;
            let mut cache = Silence::default();
            let first = cache.stream().unwrap();
            let mut pcm = vec![1u8; TAIL_BYTES + 1];
            let mut read = 0;
            first
                .Read(pcm.as_mut_ptr().cast(), 64, Some(&mut read))
                .ok()
                .unwrap();
            assert_eq!(read, 64);
            let second = cache.stream().unwrap();
            second
                .Read(pcm.as_mut_ptr().cast(), pcm.len() as u32, Some(&mut read))
                .ok()
                .unwrap();
            assert_eq!(read as usize, TAIL_BYTES);
            assert!(pcm[..TAIL_BYTES].iter().all(|&byte| byte == 0));
            let mut position = 0;
            first.Seek(0, STREAM_SEEK_CUR, Some(&mut position)).unwrap();
            assert_eq!(position, 64);
        }
    }

    #[test]
    fn resume_uses_only_the_current_reading_stream() {
        use super::{Playback, Silence, SPVOICESTATUS};
        use windows::Win32::System::Com::CoInitialize;

        unsafe {
            CoInitialize(None).unwrap();
            let _com = crate::ComGuard;
            let mut playback = Playback {
                resume_text: Some("A 🦀 café next".to_owned()),
                speech_stream: 12,
                silence_stream: 13,
                _silence: Silence::default().stream().unwrap(),
            };
            let mut status = SPVOICESTATUS {
                ulCurrentStream: 11,
                ulInputWordPos: 5,
                ..Default::default()
            };
            assert_eq!(playback.remaining_text(&status), Some("A 🦀 café next"));
            status.ulCurrentStream = 12;
            assert_eq!(playback.remaining_text(&status), Some("café next"));
            status.ulCurrentStream = 13;
            assert_eq!(playback.remaining_text(&status), None);
            playback.resume_text = None;
            status.ulCurrentStream = 12;
            assert_eq!(playback.remaining_text(&status), None);
        }
    }

    #[test]
    fn resumes_at_utf16_word_positions_without_splitting_unicode() {
        let text = "A 🦀 café next";
        assert_eq!(from_utf16_position(text, 0), text);
        assert_eq!(from_utf16_position(text, 2), "🦀 café next");
        assert_eq!(from_utf16_position(text, 3), "🦀 café next");
        assert_eq!(from_utf16_position(text, 5), "café next");
        assert_eq!(from_utf16_position(text, 10), "next");
        assert_eq!(from_utf16_position(text, 99), "");
    }
}
