//! SAPI does the muted warmup asynchronously. All COM objects stay on
//! the owning thread. Retain the token so a failed output can be reopened.
use crate::playback::{self, Playback, Silence};
use windows::core::{w, Error, Result};
use windows::Win32::Foundation::E_FAIL;
use windows::Win32::Media::Speech::{
    ISpAudio, ISpObjectToken, ISpVoice, SpMMAudioOut, SpVoice, SPF_ASYNC, SPF_IS_NOT_XML,
    SPF_PURGEBEFORESPEAK, SPRS_DONE, SPVOICESTATUS,
};
use windows::Win32::System::Com::{CoCreateInstance, CLSCTX_ALL};

enum Output {
    Warming(ISpVoice),
    Ready(ISpVoice),
    Disconnected,
}

pub(crate) struct VoiceChoice {
    output: Output,
    token: ISpObjectToken,
    pub(crate) name: String,
    pub(crate) natural: bool,
}

impl VoiceChoice {
    pub(crate) unsafe fn new(
        name: String,
        token: ISpObjectToken,
        rate: i32,
        natural: bool,
    ) -> Result<Self> {
        Ok(Self {
            output: Output::Ready(connect(&token, rate)?),
            token,
            name,
            natural,
        })
    }

    // Run once, only for the selected voice. Do not start a timer or wait
    // for the Bluetooth device to wake up before accepting shortcuts.
    pub(crate) unsafe fn prewarm(&mut self) {
        if !self.natural || !matches!(self.output, Output::Ready(_)) {
            return;
        }
        let Output::Ready(engine) = std::mem::replace(&mut self.output, Output::Disconnected)
        else {
            return;
        };
        let flags = (SPF_ASYNC.0 | SPF_IS_NOT_XML.0) as u32;
        if engine.SetVolume(0).is_ok() && engine.Speak(w!("Voxi ready"), flags, None).is_ok() {
            self.output = Output::Warming(engine);
        }
    }

    pub(crate) fn active(&self) -> Result<&ISpVoice> {
        match &self.output {
            Output::Ready(engine) => Ok(engine),
            _ => Err(Error::from(E_FAIL)),
        }
    }

    pub(crate) unsafe fn purge(&mut self) -> Result<()> {
        let result = self
            .active()
            .and_then(|engine| engine.Speak(None, SPF_PURGEBEFORESPEAK.0 as u32, None));
        if result.is_err() {
            self.disconnect();
        }
        result
    }

    pub(crate) fn disconnect(&mut self) {
        self.output = Output::Disconnected;
    }

    pub(crate) unsafe fn prepare(&mut self, rate: i32) -> Result<&ISpVoice> {
        if !matches!(self.output, Output::Ready(_)) {
            let previous = std::mem::replace(&mut self.output, Output::Disconnected);
            let engine = match previous {
                Output::Warming(engine) => {
                    finish_warmup(engine).or_else(|_| connect(&self.token, rate))?
                }
                _ => connect(&self.token, rate)?,
            };
            self.output = Output::Ready(engine);
        }
        self.active()
    }

    pub(crate) unsafe fn start(
        &mut self,
        text: &str,
        rate: i32,
        silence: &mut Silence,
        idle: bool,
    ) -> Result<Playback> {
        let natural = self.natural;
        let engine = self.prepare(rate)?;
        let result = playback::start(engine, natural, text, silence);
        // Retry only an immediately rejected request on an idle output.
        // A successfully queued reading is never replayed after a disconnect.
        if idle && result.is_err() {
            self.disconnect();
            let result = playback::start(self.prepare(rate)?, natural, text, silence);
            if result.is_err() {
                self.disconnect();
            }
            return result;
        }
        result
    }
}

unsafe fn connect(token: &ISpObjectToken, rate: i32) -> Result<ISpVoice> {
    let engine: ISpVoice = CoCreateInstance(&SpVoice, None, CLSCTX_ALL)?;
    let audio: ISpAudio = CoCreateInstance(&SpMMAudioOut, None, CLSCTX_ALL)?;
    engine.SetOutput(&audio, true)?;
    engine.SetVoice(token)?;
    engine.SetRate(rate)?;
    Ok(engine)
}

fn warmup_complete(status: &SPVOICESTATUS) -> bool {
    status.dwRunningState == SPRS_DONE.0 as u32 && status.hrLastResult.is_ok()
}

unsafe fn finish_warmup(engine: ISpVoice) -> Result<ISpVoice> {
    let mut status = SPVOICESTATUS::default();
    engine.GetStatus(&mut status, std::ptr::null_mut())?;
    if status.dwRunningState != SPRS_DONE.0 as u32 {
        // Input arrived during startup. Cancel the muted queue first.
        engine.Speak(None, SPF_PURGEBEFORESPEAK.0 as u32, None)?;
        engine.GetStatus(&mut status, std::ptr::null_mut())?;
    }
    if !warmup_complete(&status) {
        return Err(Error::from(E_FAIL));
    }
    engine.SetVolume(100)?;
    Ok(engine)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn never_unmute_an_unfinished_or_failed_warmup() {
        let mut status = SPVOICESTATUS::default();
        for state in [0, 2, 3] {
            status.dwRunningState = state;
            assert!(!warmup_complete(&status));
        }
        status.dwRunningState = SPRS_DONE.0 as u32;
        assert!(warmup_complete(&status));
        status.hrLastResult = E_FAIL;
        assert!(!warmup_complete(&status));
    }
}
