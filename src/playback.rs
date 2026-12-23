use std::time::{Duration, Instant};
use windows::core::{Error, Result, GUID, PCWSTR};
use windows::Win32::Foundation::{E_FAIL, HGLOBAL};
use windows::Win32::Media::Audio::WAVEFORMATEX;
use windows::Win32::Media::Speech::{
    ISpStream, ISpVoice, SpStream, SPF_ASYNC, SPF_IS_NOT_XML, SPF_IS_XML, SPF_PURGEBEFORESPEAK,
    SPRS_DONE, SPRS_IS_SPEAKING, SPVOICESTATUS,
};
use windows::Win32::System::Com::StructuredStorage::CreateStreamOnHGlobal;
use windows::Win32::System::Com::{CoCreateInstance, IStream, CLSCTX_ALL, STREAM_SEEK_SET};

use crate::text;

const WAVE_FORMAT: GUID = GUID::from_u128(0xc31adbae_527f_4ff5_a230_f62bb61ff70c);
const SAMPLE_RATE: u32 = 24_000;
const BYTES_PER_SAMPLE: u16 = 2;
const TAIL_MILLISECONDS: u32 = 2_000;
const TAIL_TIMEOUT: Duration = Duration::from_millis(TAIL_MILLISECONDS as u64 + 2_000);
const TAIL_BYTES: usize =
    (SAMPLE_RATE * BYTES_PER_SAMPLE as u32 * TAIL_MILLISECONDS / 1_000) as usize;

pub(crate) struct Playback {
    // Only Guy needs text to restart a reading after a speed change.
    pub(crate) resume_text: Option<String>,
    speech_stream: u32,
    last_word: u32,
    tail: Option<SilentTail>,
    waiting: Option<Instant>,
}

#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub(crate) enum Phase {
    Waiting,
    Speaking,
    Tail,
    Done,
    Failed,
}

impl Playback {
    pub(crate) fn phase(&mut self, status: &SPVOICESTATUS, now: Instant) -> Phase {
        let done = status.dwRunningState == SPRS_DONE.0 as u32;
        let last = self
            .tail
            .as_ref()
            .map_or(self.speech_stream, |tail| tail.id);
        // Status may briefly refer to a request that has just been purged.
        // Do not blame a new reading for an older stream's HRESULT.
        let current = status.ulCurrentStream;
        if done
            && status.hrLastResult.is_err()
            && status.ulLastStreamQueued == last
            && (current == 0 || current == self.speech_stream || current == last)
        {
            return Phase::Failed;
        }
        if done && (status.ulLastStreamQueued == last || status.ulLastStreamQueued == 0) {
            return Phase::Done;
        }
        if let Some(tail) = &mut self.tail {
            if current == tail.id {
                let since = *tail.started.get_or_insert(now);
                return if now.saturating_duration_since(since) >= TAIL_TIMEOUT {
                    Phase::Failed
                } else {
                    Phase::Tail
                };
            }
        }
        if current == self.speech_stream && status.dwRunningState == SPRS_IS_SPEAKING.0 as u32 {
            self.waiting = None;
            self.last_word = self.last_word.max(status.ulInputWordPos);
            return Phase::Speaking;
        }
        // Zero means waiting for the output, not end of speech. This grace
        // applies only to a missing stream, never to a long active reading.
        let since = *self.waiting.get_or_insert(now);
        if now.saturating_duration_since(since) >= Duration::from_secs(10) {
            Phase::Failed
        } else {
            Phase::Waiting
        }
    }

    pub(crate) fn is_in_tail(&self, status: &SPVOICESTATUS) -> bool {
        self.tail
            .as_ref()
            .is_some_and(|tail| status.ulCurrentStream == tail.id)
    }

    pub(crate) fn remaining_text(&self, status: &SPVOICESTATUS) -> Option<&str> {
        if self.is_in_tail(status) {
            return None;
        }
        // A route change can temporarily hide the active stream. Do not
        // restart from the beginning when speed changes during that gap.
        let position = self.last_word as usize;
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

struct SilentTail {
    id: u32,
    started: Option<Instant>,
    // Keep each queued stream alive with its own seek position.
    _source: ISpStream,
}

// Only an accepted text request can have a protective tail.
fn enqueue(
    speak: impl FnOnce() -> Result<u32>,
    append_silence: impl FnOnce() -> Result<SilentTail>,
) -> Result<Playback> {
    let speech_stream = speak()?;
    // Speech already belongs to SAPI. A rejected tail must never cancel
    // or replay it through the fallback voice.
    let tail = append_silence().ok();
    Ok(Playback {
        resume_text: None,
        speech_stream,
        last_word: 0,
        waiting: None,
        tail,
    })
}

pub(crate) unsafe fn start(
    engine: &ISpVoice,
    natural: bool,
    processed: &str,
    tail: &mut Silence,
) -> Result<Playback> {
    let mode = if natural { SPF_IS_NOT_XML } else { SPF_IS_XML };
    let wide = text::speech_input(processed, natural);
    enqueue(
        || {
            let mut id = 0;
            engine.Speak(
                PCWSTR(wide.as_ptr()),
                (SPF_ASYNC.0 | SPF_PURGEBEFORESPEAK.0 | mode.0) as u32,
                Some(&mut id),
            )?;
            Ok(id)
        },
        || {
            let stream = tail.stream()?;
            let mut id = 0;
            engine.SpeakStream(&stream, SPF_ASYNC.0 as u32, Some(&mut id))?;
            Ok(SilentTail {
                id,
                _source: stream,
                started: None,
            })
        },
    )
}

#[cfg(test)]
mod tests {
    use super::from_utf16_position;

    #[test]
    fn failed_silence_never_cancels_accepted_speech() {
        let playback = super::enqueue(|| Ok(42), || Err(super::E_FAIL.into()))
            .expect("accepted speech must keep playing");
        assert_eq!(playback.speech_stream, 42);
        assert!(playback.tail.is_none());
    }

    #[test]
    fn rejected_text_never_schedules_silence() {
        let result = super::enqueue(|| Err(super::E_FAIL.into()), || panic!("unexpected tail"));
        assert!(result.is_err());
    }

    #[test]
    fn disconnect_only_invalidates_the_current_finished_request() {
        use super::{Instant, Phase, E_FAIL, SPVOICESTATUS};
        let mut playback = super::enqueue(|| Ok(42), || Err(E_FAIL.into())).unwrap();
        let now = Instant::now();
        let mut status = SPVOICESTATUS {
            ulLastStreamQueued: 41,
            ulCurrentStream: 41,
            dwRunningState: 1,
            hrLastResult: E_FAIL,
            ..Default::default()
        };
        assert_eq!(playback.phase(&status, now), Phase::Waiting);
        status.ulLastStreamQueued = 42;
        status.dwRunningState = 2;
        assert_eq!(playback.phase(&status, now), Phase::Waiting);
        status.ulCurrentStream = 42;
        assert_eq!(playback.phase(&status, now), Phase::Speaking);
        status.dwRunningState = 1;
        assert_eq!(playback.phase(&status, now), Phase::Failed);
        status.hrLastResult = Default::default();
        assert_eq!(playback.phase(&status, now), Phase::Done);
    }

    #[test]
    fn output_waiting_is_bounded_but_reading_has_no_time_limit() {
        use super::{Duration, Instant, Phase, E_FAIL, SPVOICESTATUS};
        let mut playback = super::enqueue(|| Ok(7), || Err(E_FAIL.into())).unwrap();
        let start = Instant::now();
        let mut status = SPVOICESTATUS {
            ulLastStreamQueued: 7,
            ..Default::default()
        };
        assert_eq!(playback.phase(&status, start), Phase::Waiting);
        assert_eq!(
            playback.phase(&status, start + Duration::from_secs(2)),
            Phase::Waiting
        );
        assert_eq!(
            playback.phase(&status, start + Duration::from_secs(11)),
            Phase::Failed
        );
        status.dwRunningState = 2;
        status.ulCurrentStream = 7;
        assert_eq!(
            playback.phase(&status, start + Duration::from_secs(3600)),
            Phase::Speaking
        );
    }

    #[test]
    fn only_the_observed_tail_expires_after_its_duration_plus_grace() {
        use super::{Duration, Instant, Phase, Silence, SilentTail, SPVOICESTATUS};
        use windows::Win32::System::Com::CoInitialize;
        unsafe {
            CoInitialize(None).unwrap();
            let _com = crate::ComGuard;
            let mut cache = Silence::default();
            let mut next = || {
                super::enqueue(
                    || Ok(1),
                    || {
                        Ok(SilentTail {
                            id: 2,
                            _source: cache.stream()?,
                            started: None,
                        })
                    },
                )
                .unwrap()
            };
            let mut playback = next();
            let start = Instant::now();
            let status = SPVOICESTATUS {
                ulLastStreamQueued: 2,
                ulCurrentStream: 2,
                dwRunningState: 2,
                ..Default::default()
            };
            assert_eq!(playback.phase(&status, start), Phase::Tail);
            assert_eq!(
                playback.phase(&status, start + Duration::from_secs(3)),
                Phase::Tail
            );
            let later = start + super::TAIL_TIMEOUT;
            assert_eq!(playback.phase(&status, later), Phase::Failed);
            assert_eq!(next().phase(&status, later), Phase::Tail);
        }
    }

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
                last_word: 0,
                waiting: None,
                tail: Some(super::SilentTail {
                    id: 13,
                    started: None,
                    _source: Silence::default().stream().unwrap(),
                }),
            };
            let mut status = SPVOICESTATUS {
                ulCurrentStream: 11,
                ulInputWordPos: 5,
                ..Default::default()
            };
            assert_eq!(playback.remaining_text(&status), Some("A 🦀 café next"));
            status.ulCurrentStream = 12;
            status.dwRunningState = 2;
            assert_eq!(
                playback.phase(&status, super::Instant::now()),
                super::Phase::Speaking
            );
            assert_eq!(playback.remaining_text(&status), Some("café next"));
            status.ulCurrentStream = 0;
            status.ulInputWordPos = 0;
            assert_eq!(
                playback.phase(&status, super::Instant::now()),
                super::Phase::Waiting
            );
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
