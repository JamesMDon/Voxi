use std::mem::size_of;
use std::os::windows::ffi::OsStrExt;
use std::path::Path;
use windows::core::{w, Error, Result, GUID, PCWSTR};
use windows::Win32::Foundation::{E_FAIL, HANDLE};
use windows::Win32::Media::Speech::{IEnumSpObjectTokens, ISpObjectToken};
use windows::Win32::System::ApplicationInstallationAndServicing::{
    ActivateActCtx, CreateActCtxW, DeactivateActCtx, ReleaseActCtx, ACTCTXW,
};
use windows::Win32::System::Com::{CoCreateInstance, CLSCTX_ALL};

mod config;

const ENUMERATOR: GUID = GUID::from_u128(0xb8b9e38f_e5a2_4661_9fde_4ac7377aa6f6);

pub(crate) struct NaturalVoice {
    pub(crate) token: ISpObjectToken,
    pub(crate) runtime: NaturalRuntime,
}

pub(crate) struct NaturalRuntime {
    activation: HANDLE,
    cookie: usize,
}

impl Drop for NaturalRuntime {
    fn drop(&mut self) {
        unsafe {
            let _ = DeactivateActCtx(0, self.cookie);
            ReleaseActCtx(self.activation);
        }
    }
}

pub(crate) unsafe fn load_guy() -> Result<Option<NaturalVoice>> {
    let Some(executable) = std::env::current_exe().ok() else {
        return Ok(None);
    };
    let Some(parent) = executable.parent() else {
        return Ok(None);
    };
    let runtime_dir = parent.join("runtime").join("natural");
    load_from(&runtime_dir)
}

unsafe fn load_from(runtime_dir: &Path) -> Result<Option<NaturalVoice>> {
    let manifest = runtime_dir.join("adapter.manifest");
    if !manifest.is_file() || !runtime_dir.join("NaturalVoiceSAPIAdapter.dll").is_file() {
        return Ok(None);
    }
    let runtime = activate(&manifest)?;
    // Only enumeration needs the offline flags. Restore the configuration
    // before starting the voice or opening a playback device.
    let _config = config::AdapterConfig::create()?;
    let enumerator: IEnumSpObjectTokens = CoCreateInstance(&ENUMERATOR, None, CLSCTX_ALL)?;
    let mut count = 0;
    enumerator.GetCount(&mut count)?;
    for index in 0..count {
        let Ok(token) = enumerator.Item(index) else {
            continue;
        };
        let Ok(name) = crate::token_name(&token) else {
            continue;
        };
        // The adapter may return cached tokens from an earlier enumeration.
        // A familiar name alone does not distinguish local from cloud voices.
        let Ok(kind) = token
            .OpenKey(w!("Attributes"))
            .and_then(|attrs| attrs.GetStringValue(w!("NaturalVoiceType")))
            .and_then(|value| crate::take_sapi_string(value))
        else {
            continue;
        };
        if local_guy(&name, &kind) {
            return Ok(Some(NaturalVoice { token, runtime }));
        }
    }
    Err(Error::new(
        E_FAIL,
        "The bundled Microsoft Guy voice was not found.".into(),
    ))
}

fn local_guy(name: &str, kind: &str) -> bool {
    kind.eq_ignore_ascii_case("Narrator;Local")
        && name
            .split(|ch: char| !ch.is_alphanumeric())
            .any(|word| word.eq_ignore_ascii_case("Guy"))
}

unsafe fn activate(manifest: &Path) -> Result<NaturalRuntime> {
    let source: Vec<_> = manifest.as_os_str().encode_wide().chain(Some(0)).collect();
    let activation = CreateActCtxW(&ACTCTXW {
        cbSize: size_of::<ACTCTXW>() as u32,
        lpSource: PCWSTR(source.as_ptr()),
        ..Default::default()
    })?;
    let mut cookie = 0;
    if let Err(error) = ActivateActCtx(activation, &mut cookie) {
        ReleaseActCtx(activation);
        return Err(error);
    }
    Ok(NaturalRuntime { activation, cookie })
}

#[cfg(test)]
mod tests {
    #[test]
    fn only_confirmed_local_guy_tokens_are_eligible() {
        let name = "Microsoft Guy (Natural) - English (United States)";
        assert!(super::local_guy(name, "Narrator;Local"));
        for kind in ["Edge;Cloud", "Azure;Cloud", "", "Narrator;Local;Cloud"] {
            assert!(!super::local_guy(name, kind));
        }
        assert!(!super::local_guy("Microsoft Nguyen", "Narrator;Local"));
    }
}
