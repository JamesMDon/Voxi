// Voxi - lightweight Windows SAPI tray app

#![windows_subsystem = "windows"]

use arboard::Clipboard;
use std::cell::RefCell;
use std::time::{Duration, Instant};
use windows::core::*;
use windows::Win32::Foundation::*;
use windows::Win32::Media::Speech::*;
use windows::Win32::System::Com::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::CreateMutexW;
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::*;

mod hotkeys;
mod menu;
mod menu_icons;
mod natural;
mod playback;
mod settings;
mod voice;
use voice::VoiceChoice;
mod text;
mod words;

use hotkeys::{Modifier, HK_EXIT, HK_READ, HK_SPEED, HK_VOICE};
use menu::{
    create_context_menu, update_read_menu_item, update_setting_items, MenuGuard, ReadAction,
    IDM_EDIT_WORDS, IDM_EXIT, IDM_FILTER_ABBREVIATIONS, IDM_FILTER_ALL, IDM_FILTER_CLEANUP,
    IDM_FILTER_EMOJI, IDM_FILTER_NONE, IDM_FILTER_PRONUNCIATION, IDM_HOTKEYS_FIRST, IDM_NEXT_SPEED,
    IDM_NEXT_VOICE, IDM_READ, IDM_STOP,
};

const APP_NAME: PCWSTR = w!("Voxi");
const APP_CLASS: PCWSTR = w!("Voxi_Class");
const APP_MUTEX: PCWSTR = w!("Local\\Voxi.SingleInstance");
const APP_ICON_ACTIVE_ID: usize = 1;
const APP_ICON_IDLE_ID: usize = 2;

struct Speed {
    rate: i32,
    label: &'static str,
}

const SPEEDS: [Speed; 3] = [
    Speed {
        rate: 0,
        label: "Slow",
    },
    Speed {
        rate: 5,
        label: "Mid",
    },
    Speed {
        rate: 10,
        label: "Fast",
    },
];
const DEFAULT_SPEED_IDX: usize = 2;

const WM_TRAY_ICON: u32 = WM_USER + 1;
const ID_TRAY_ICON: u32 = 1001;
const ID_TIMER_CHECK: usize = 1002;

const SPEECH_START_GRACE: Duration = Duration::from_millis(750);
const STATUS_ERROR_GRACE: Duration = Duration::from_secs(2);

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum SpeechKind {
    #[default]
    Reading,
    Announcement,
}

#[derive(Default)]
struct SpeechActivity {
    requested_at: Option<Instant>,
    status_failed_at: Option<Instant>,
    observed_running: bool,
    kind: SpeechKind,
}

impl SpeechActivity {
    fn begin(&mut self, kind: SpeechKind, now: Instant) {
        self.requested_at = Some(now);
        self.status_failed_at = None;
        self.observed_running = false;
        self.kind = kind;
    }

    fn stop(&mut self) {
        self.requested_at = None;
        self.status_failed_at = None;
        self.observed_running = false;
    }

    fn is_active(&self) -> bool {
        self.requested_at.is_some()
    }

    fn is_reading(&self) -> bool {
        self.is_active() && self.kind == SpeechKind::Reading
    }

    fn read_action(&self) -> ReadAction {
        if self.is_active() {
            ReadAction::Stop
        } else {
            ReadAction::Read
        }
    }

    fn status_failed(&mut self, now: Instant) -> bool {
        let since = *self.status_failed_at.get_or_insert(now);
        now.saturating_duration_since(since) >= STATUS_ERROR_GRACE
    }

    fn observe(&mut self, sapi_is_running: bool, in_tail: bool, now: Instant) -> bool {
        self.status_failed_at = None;
        let Some(requested_at) = self.requested_at else {
            return false;
        };

        // The device can still be playing protective silence after the speech
        // has finished. Presentation and controls are already idle at that point.
        if in_tail {
            self.stop();
            return true;
        }

        if sapi_is_running {
            self.observed_running = true;
            return false;
        }

        if self.observed_running
            || now.saturating_duration_since(requested_at) >= SPEECH_START_GRACE
        {
            self.stop();
            return true;
        }

        false
    }
}

struct AppState {
    voices: Vec<VoiceChoice>,
    voice_idx: usize,
    speed_idx: usize,
    filter_options: text::FilterOptions,
    words: words::Words,
    modifier: Modifier,
    keys_registered: bool,
    speech: SpeechActivity,
    playback: Option<playback::Playback>,
    silence: playback::Silence,
    open_menu: Option<HMENU>,
    menu_icons: Option<menu_icons::MenuIcons>,
    idle_icon: HICON,
    active_icon: HICON,
    taskbar_created_message: u32,
    _natural_runtime: Option<natural::NaturalRuntime>,
}

impl AppState {
    fn active_hotkeys(&self) -> Option<Modifier> {
        self.keys_registered.then_some(self.modifier)
    }
}

thread_local! {
    static STATE: RefCell<Option<AppState>> = const { RefCell::new(None) };
}

struct StateGuard;

impl Drop for StateGuard {
    fn drop(&mut self) {
        STATE.with(|cell| {
            cell.borrow_mut().take();
        });
    }
}

struct ComGuard;

impl Drop for ComGuard {
    fn drop(&mut self) {
        unsafe { CoUninitialize() };
    }
}

struct InstanceGuard(HANDLE);

impl InstanceGuard {
    unsafe fn acquire() -> Result<Option<Self>> {
        let handle = CreateMutexW(None, false, APP_MUTEX)?;
        let already_running = matches!(
            GetLastError(),
            Err(error) if error.code() == HRESULT::from_win32(ERROR_ALREADY_EXISTS.0)
        );

        if already_running {
            CloseHandle(handle)?;
            Ok(None)
        } else {
            Ok(Some(Self(handle)))
        }
    }
}

impl Drop for InstanceGuard {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

fn with_state<F, R>(f: F) -> Option<R>
where
    F: FnOnce(&mut AppState) -> R,
{
    // COM & shell calls made while the state is borrowed can pump messages and re-enter
    // wnd_proc. Skip the nested message rather than panic, which aborts inside wnd_proc.
    STATE.with(|cell| cell.try_borrow_mut().ok()?.as_mut().map(f))
}

fn main() {
    if let Err(error) = run() {
        show_message(
            None,
            "Voxi could not start",
            &error.to_string(),
            MB_OK | MB_ICONERROR,
        );
    }
}

fn run() -> Result<()> {
    unsafe {
        let Some(_instance_guard) = InstanceGuard::acquire()? else {
            return Ok(());
        };

        text::initialize();

        CoInitialize(None)?;
        let _com_guard = ComGuard;

        let instance = GetModuleHandleW(None)?;
        let hinstance: HINSTANCE = instance.into();
        let idle_icon = LoadIconW(hinstance, icon_resource(APP_ICON_IDLE_ID))?;
        let active_icon = LoadIconW(hinstance, icon_resource(APP_ICON_ACTIVE_ID))?;
        let taskbar_created_message = RegisterWindowMessageW(w!("TaskbarCreated"));
        if taskbar_created_message == 0 {
            return Err(Error::from_win32());
        }

        let wnd_class = WNDCLASSW {
            lpfnWndProc: Some(wnd_proc),
            hInstance: hinstance,
            hIcon: idle_icon,
            lpszClassName: APP_CLASS,
            ..Default::default()
        };
        if RegisterClassW(&wnd_class) == 0 {
            return Err(Error::from_win32());
        }

        let hwnd = CreateWindowExW(
            WINDOW_EX_STYLE::default(),
            APP_CLASS,
            APP_NAME,
            WINDOW_STYLE::default(),
            0,
            0,
            0,
            0,
            None,
            None,
            hinstance,
            None,
        );
        if hwnd.0 == 0 {
            return Err(Error::from_win32());
        }

        let preferences = settings::load();
        let speed_idx = SPEEDS
            .iter()
            .position(|speed| speed.rate == preferences.speed)
            .unwrap_or(DEFAULT_SPEED_IDX);
        let (voices, natural_runtime) = load_voices(SPEEDS[speed_idx].rate)?;
        let voice_idx = preferences
            .voice_name
            .as_deref()
            .and_then(|preferred| {
                voices
                    .iter()
                    .position(|voice| voice.name.eq_ignore_ascii_case(preferred))
            })
            .unwrap_or(0);

        // Keep the tray usable even if another app claimed a shortcut.
        let key_error = hotkeys::switch(hwnd, None, preferences.hotkeys).err();
        STATE.with(|cell| {
            *cell.borrow_mut() = Some(AppState {
                voices,
                voice_idx,
                speed_idx,
                filter_options: preferences.filters,
                words: words::Words::default(),
                modifier: preferences.hotkeys,
                keys_registered: key_error.is_none(),
                speech: SpeechActivity::default(),
                playback: None,
                silence: playback::Silence::default(),
                open_menu: None,
                menu_icons: None,
                idle_icon,
                active_icon,
                taskbar_created_message,
                _natural_runtime: natural_runtime,
            });
        });
        let _state_guard = StateGuard;

        with_state(|state| init_tray(hwnd, state)).transpose()?;
        with_state(|state| state.voices[state.voice_idx].prewarm());
        if let Some(error) = key_error {
            show_message(Some(hwnd), "Voxi hotkeys are off",
                &format!("{error}\n\nRight-click Voxi in the tray & choose Hotkeys to retry or change them."),
                MB_OK | MB_ICONWARNING);
        }
        let loop_result = message_loop();

        if let Some(current) = with_state(|state| state.active_hotkeys()).flatten() {
            hotkeys::unregister(hwnd, current);
        }
        let _ = Shell_NotifyIconW(NIM_DELETE, &get_nid(hwnd));

        loop_result
    }
}

unsafe fn load_voices(
    default_rate: i32,
) -> Result<(Vec<VoiceChoice>, Option<natural::NaturalRuntime>)> {
    let mut voices = Vec::with_capacity(2);
    let mut natural_runtime = None;

    if let Ok(Some(voice)) = natural::load_guy() {
        if let Ok(guy) = VoiceChoice::new("Guy".to_owned(), voice.token, default_rate, true) {
            voices.push(guy);
            natural_runtime = Some(voice.runtime);
        }
    }

    // A missing or broken system voice must not prevent an already working
    // Guy from starting.
    match load_eva(default_rate) {
        Ok(Some(voice)) => voices.push(voice),
        Err(error) if voices.is_empty() => return Err(error),
        _ => {}
    }
    if voices.is_empty() {
        return Err(Error::new(
            E_FAIL,
            "Neither Microsoft Guy nor Microsoft Eva is available.".into(),
        ));
    }
    Ok((voices, natural_runtime))
}

unsafe fn load_eva(default_rate: i32) -> Result<Option<VoiceChoice>> {
    let category: ISpObjectTokenCategory =
        CoCreateInstance(&SpObjectTokenCategory, None, CLSCTX_ALL)?;
    category.SetId(
        w!("HKEY_LOCAL_MACHINE\\SOFTWARE\\Microsoft\\Speech\\Voices"),
        false,
    )?;
    let token_enum = category.EnumTokens(None, None)?;
    let mut count = 0;
    token_enum.GetCount(&mut count)?;

    let mut last_error = None;
    for index in 0..count {
        let Ok(token) = token_enum.Item(index) else {
            continue;
        };
        let Ok(name) = token_name(&token) else {
            continue;
        };
        if name.to_lowercase().contains("eva") {
            match VoiceChoice::new(friendly_voice_name(&name), token, default_rate, false) {
                Ok(voice) => return Ok(Some(voice)),
                Err(error) => last_error = Some(error),
            }
        }
    }
    match last_error {
        Some(error) => Err(error),
        None => Ok(None),
    }
}

unsafe fn token_name(token: &ISpObjectToken) -> Result<String> {
    take_sapi_string(token.GetStringValue(None)?)
}

unsafe fn take_sapi_string(value: PWSTR) -> Result<String> {
    let name = value.to_string();
    CoTaskMemFree(Some(value.as_ptr().cast()));
    Ok(name?)
}

unsafe fn message_loop() -> Result<()> {
    let mut msg = MSG::default();
    loop {
        let result = GetMessageW(&mut msg, None, 0, 0);
        if result.0 == -1 {
            return Err(Error::from_win32());
        }
        if result.0 == 0 {
            return Ok(());
        }
        TranslateMessage(&msg);
        DispatchMessageW(&msg);
    }
}

unsafe extern "system" fn wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if with_state(|state| msg == state.taskbar_created_message).unwrap_or(false) {
        let result = with_state(|state| init_tray(hwnd, state).map_err(|error| error.to_string()));
        report_action_result(hwnd, "Could not restore the tray icon", result);
        return LRESULT(0);
    }

    match msg {
        WM_TIMER => {
            if wparam.0 == ID_TIMER_CHECK {
                check_icon_state(hwnd);
            }
            LRESULT(0)
        }
        WM_HOTKEY => {
            let action =
                with_state(|state| hotkeys::action(state.active_hotkeys(), wparam.0 as i32))
                    .flatten();
            let Some(action) = action else {
                return LRESULT(0);
            };
            hotkeys::mask_alt_menu();
            match action {
                HK_READ => control_reading(hwnd, None),
                HK_SPEED => cycle_speed(hwnd),
                HK_VOICE => cycle_voice(hwnd),
                HK_EXIT => request_exit(hwnd),
                _ => {}
            }
            LRESULT(0)
        }
        WM_TRAY_ICON => {
            if lparam.0 as u32 == WM_LBUTTONUP {
                control_reading(hwnd, None);
            } else if lparam.0 as u32 == WM_RBUTTONUP {
                let result = show_context_menu(hwnd).map_err(|error| error.to_string());
                report_action_result(hwnd, "Could not open the Voxi menu", Some(result));
            }
            LRESULT(0)
        }
        WM_COMMAND => {
            match wparam.0 & 0xFFFF {
                IDM_READ => control_reading(hwnd, Some(ReadAction::Read)),
                IDM_STOP => control_reading(hwnd, Some(ReadAction::Stop)),
                IDM_NEXT_SPEED => cycle_speed(hwnd),
                IDM_NEXT_VOICE => cycle_voice(hwnd),
                IDM_EXIT => request_exit(hwnd),
                IDM_FILTER_ALL => set_filter_options(hwnd, |_| text::FilterOptions::ALL),
                IDM_FILTER_NONE => set_filter_options(hwnd, |_| text::FilterOptions::NONE),
                IDM_FILTER_CLEANUP => set_filter_options(hwnd, |options| {
                    options.toggled(text::FilterCategory::Cleanup)
                }),
                IDM_FILTER_PRONUNCIATION => set_filter_options(hwnd, |options| {
                    options.toggled(text::FilterCategory::Pronunciation)
                }),
                IDM_FILTER_ABBREVIATIONS => set_filter_options(hwnd, |options| {
                    options.toggled(text::FilterCategory::Abbreviations)
                }),
                IDM_FILTER_EMOJI => {
                    set_filter_options(hwnd, |options| options.toggled(text::FilterCategory::Emoji))
                }
                IDM_EDIT_WORDS => edit_words(hwnd),
                id if (IDM_HOTKEYS_FIRST..IDM_HOTKEYS_FIRST + Modifier::ALL.len())
                    .contains(&id) =>
                {
                    set_hotkeys(hwnd, Modifier::ALL[id - IDM_HOTKEYS_FIRST])
                }
                _ => {}
            }
            LRESULT(0)
        }
        WM_DESTROY => {
            PostQuitMessage(0);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

unsafe fn request_exit(hwnd: HWND) {
    if let Err(error) = DestroyWindow(hwnd) {
        show_message(
            Some(hwnd),
            "Voxi",
            &format!("Could not exit Voxi.\n\n{error}"),
            MB_OK | MB_ICONERROR,
        );
    }
}

unsafe fn check_icon_state(hwnd: HWND) {
    with_state(|state| {
        let _ = refresh_speech_state(hwnd, state);
    });
}

// Poll only while SAPI owns a queue, including its silent tail. Replacing
// speech reuses the existing timer. A late WM_TIMER is harmless when idle.
unsafe fn clear_playback(hwnd: HWND, state: &mut AppState) {
    state.speech.stop();
    if state.playback.take().is_some() {
        let _ = KillTimer(hwnd, ID_TIMER_CHECK);
    }
}

unsafe fn stop_playback(hwnd: HWND, state: &mut AppState) -> Result<()> {
    if state.playback.is_some() {
        let result = state.voices[state.voice_idx].purge();
        clear_playback(hwnd, state);
        if let Err(error) = result {
            let _ = update_tray(hwnd, state);
            return Err(error);
        }
    }
    Ok(())
}

// Do not replay clipboard text automatically on a different device.
// Reopen the output from the retained token on the next explicit action.
unsafe fn discard_output(hwnd: HWND, state: &mut AppState) {
    let _ = stop_playback(hwnd, state);
    state.voices[state.voice_idx].disconnect();
    let _ = update_tray(hwnd, state);
}

// The timer and controls share the same speech state. Refresh on input too, so
// a hotkey at the speech/tail boundary does not depend on the next timer tick.
unsafe fn refresh_speech_state(hwnd: HWND, state: &mut AppState) -> Result<Option<SPVOICESTATUS>> {
    use playback::Phase;
    let Some(playback) = &mut state.playback else {
        return Ok(None);
    };

    let mut status = SPVOICESTATUS::default();
    let engine = state.voices[state.voice_idx].active()?;
    let now = Instant::now();
    if let Err(error) = engine.GetStatus(&mut status, std::ptr::null_mut()) {
        if state.speech.status_failed(now) {
            discard_output(hwnd, state);
        }
        return Err(error);
    }
    let phase = playback.phase(&status, now);
    if phase == Phase::Failed {
        discard_output(hwnd, state);
        return Ok(None);
    }
    state.speech.status_failed_at = None;
    if phase == Phase::Waiting {
        return Ok(Some(status));
    }
    let changed = state
        .speech
        .observe(phase == Phase::Speaking, playback.is_in_tail(&status), now);
    // Becoming idle must not cancel or release the queued protective tail.
    if phase == Phase::Done && !state.speech.is_active() {
        clear_playback(hwnd, state);
    }
    if changed {
        update_tray(hwnd, state)?;
    }
    Ok(Some(status))
}

unsafe fn control_reading(hwnd: HWND, requested: Option<ReadAction>) {
    let result = with_state(|state| -> std::result::Result<(), String> {
        let was_playing = state.speech.is_active();
        let refreshed = refresh_speech_state(hwnd, state);
        // A device failure discovered by Stop must not turn into a fresh read.
        if requested.is_none()
            && was_playing
            && state.playback.is_none()
            && !matches!(refreshed, Ok(Some(_)))
        {
            return Ok(());
        }
        // Menu commands retain their displayed intent even if speech finishes
        // between rendering the item and clicking it. Hotkeys and tray clicks toggle.
        let action = requested.unwrap_or_else(|| state.speech.read_action());
        if action == ReadAction::Stop {
            stop_playback(hwnd, state).map_err(|error| error.to_string())?;
            update_tray(hwnd, state).map_err(|error| error.to_string())?;
            return Ok(());
        }

        let mut clipboard = Clipboard::new().map_err(|error| error.to_string())?;
        let Some(clipboard_text) = readable_clipboard_text(clipboard.get_text())? else {
            return Ok(());
        };
        if !clipboard_text.trim().is_empty() {
            let processed = state.words.read(clipboard_text, state.filter_options);
            speak_processed_text(hwnd, state, state.voice_idx, processed, SpeechKind::Reading)
                .map_err(|error| error.to_string())?;
        }
        Ok(())
    });
    report_action_result(hwnd, "Could not read the clipboard", result);
}

fn readable_clipboard_text(
    result: std::result::Result<String, arboard::Error>,
) -> std::result::Result<Option<String>, String> {
    match result {
        Ok(text) => Ok(Some(text)),
        Err(arboard::Error::ContentNotAvailable) => Ok(None),
        Err(error) => Err(error.to_string()),
    }
}

unsafe fn cycle_voice(hwnd: HWND) {
    let result = with_state(|state| -> std::result::Result<(), String> {
        if state.voices.is_empty() {
            return Err("No voices are available.".to_owned());
        }

        let next_idx = (state.voice_idx + 1) % state.voices.len();
        let name = text::to_plain_text(&state.voices[next_idx].name, text::FilterOptions::ALL);
        speak_processed_text(hwnd, state, next_idx, name, SpeechKind::Announcement)
            .map_err(|error| error.to_string())?;
        persist_settings(state);
        Ok(())
    });
    report_action_result(hwnd, "Could not change the voice", result);
}

unsafe fn cycle_speed(hwnd: HWND) {
    let result = with_state(|state| -> std::result::Result<(), String> {
        let status = refresh_speech_state(hwnd, state).map_err(|error| error.to_string())?;
        let reading = state.speech.is_reading();
        let remaining = if reading && state.voices[state.voice_idx].natural {
            state
                .playback
                .as_ref()
                .zip(status.as_ref())
                .and_then(|(playback, status)| playback.remaining_text(status))
                .map(str::to_owned)
        } else {
            None
        };
        let next_idx = (state.speed_idx + 1) % SPEEDS.len();
        let speed = &SPEEDS[next_idx];
        state.voices[state.voice_idx]
            .prepare(speed.rate)
            .and_then(|engine| engine.SetRate(speed.rate))
            .map_err(|error| error.to_string())?;
        state.speed_idx = next_idx;
        if reading {
            // Guy cannot change rate mid-utterance. Resume its current word;
            // Eva applies SetRate directly. Never interrupt with an announcement.
            if let Some(remaining) = remaining {
                speak_processed_text(hwnd, state, state.voice_idx, remaining, SpeechKind::Reading)
                    .map_err(|error| error.to_string())?;
            } else {
                update_tray(hwnd, state).map_err(|error| error.to_string())?;
            }
        } else {
            // Announcements are replaceable feedback, never resumable reading.
            let label = text::to_plain_text(speed.label, text::FilterOptions::ALL);
            speak_processed_text(
                hwnd,
                state,
                state.voice_idx,
                label,
                SpeechKind::Announcement,
            )
            .map_err(|error| error.to_string())?;
        }
        persist_settings(state);
        Ok(())
    });
    report_action_result(hwnd, "Could not change the speech speed", result);
}

fn set_filter_options(hwnd: HWND, change: impl FnOnce(text::FilterOptions) -> text::FilterOptions) {
    let result = with_state(|state| {
        state.filter_options = change(state.filter_options);
        save_settings(state)
    });
    report_action_result(hwnd, "Could not save the text filters", result);
}

unsafe fn set_hotkeys(hwnd: HWND, next: Modifier) {
    let result = with_state(|state| {
        hotkeys::switch(hwnd, state.active_hotkeys(), next)?;
        state.modifier = next;
        state.keys_registered = true;
        save_settings(state).map_err(|error| {
            format!("The new hotkeys work for this session but could not be saved.\n\n{error}")
        })
    });
    report_action_result(hwnd, "Voxi hotkeys", result);
}

unsafe fn edit_words(hwnd: HWND) {
    use std::os::windows::ffi::OsStrExt;
    // ShellExecute can pump messages. Release the state borrow first.
    let Some(file) = with_state(|state| state.words.ensure_file()) else {
        return;
    };
    let result = file.map_err(|error| error.to_string()).and_then(|path| {
        let file: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
        let opened = ShellExecuteW(
            hwnd,
            w!("open"),
            PCWSTR(file.as_ptr()),
            None,
            None,
            SW_SHOWNORMAL,
        );
        if opened.0 > 32 {
            Ok(())
        } else {
            Err(format!("Open {} in a text editor.", path.display()))
        }
    });
    report_action_result(hwnd, "Could not open your pronunciations", Some(result));
}

fn save_settings(state: &AppState) -> std::result::Result<(), String> {
    settings::save(&settings::AppSettings {
        voice_name: state
            .voices
            .get(state.voice_idx)
            .map(|voice| voice.name.clone()),
        speed: SPEEDS[state.speed_idx].rate,
        filters: state.filter_options,
        hotkeys: state.modifier,
    })
    .map_err(|error| error.to_string())
}

// Voice & speed changes are frequent hotkey actions: remembering them is best effort,
// and a read-only AppData folder must not interrupt speech with error dialogs.
fn persist_settings(state: &AppState) {
    let _ = save_settings(state);
}

unsafe fn queue_speech(
    hwnd: HWND,
    state: &mut AppState,
    target: usize,
    processed: &str,
) -> Result<(usize, playback::Playback)> {
    let rate = SPEEDS[state.speed_idx].rate;
    let switching = target != state.voice_idx;
    if switching {
        // Validate the new voice before interrupting the existing reading.
        state.voices[target].prepare(rate)?.SetRate(rate)?;
        stop_playback(hwnd, state)?;
    }
    let voice = &mut state.voices[target];
    let error = match voice.start(
        processed,
        rate,
        &mut state.silence,
        state.playback.is_none(),
    ) {
        Ok(playback) => return Ok((target, playback)),
        Err(error) if !voice.natural => return Err(error),
        Err(error) => error,
    };

    let Some(fallback) = state.voices.iter().position(|voice| !voice.natural) else {
        return Err(error);
    };
    // Guy may still have an older reading queued if the new request failed.
    state.voices[fallback].prepare(rate)?.SetRate(rate)?;
    stop_playback(hwnd, state)?;
    let voice = &mut state.voices[fallback];
    // When a voice switch failed, announce the voice actually in use.
    let announcement;
    let text = if switching {
        announcement = text::to_plain_text(&voice.name, text::FilterOptions::ALL);
        &announcement
    } else {
        processed
    };
    let playback = voice.start(text, rate, &mut state.silence, true)?;
    Ok((fallback, playback))
}

unsafe fn speak_processed_text(
    hwnd: HWND,
    state: &mut AppState,
    target: usize,
    processed: String,
    kind: SpeechKind,
) -> Result<()> {
    if processed.trim().is_empty() {
        return Ok(());
    }
    let (selected, mut playback) = match queue_speech(hwnd, state, target, &processed) {
        Ok(queued) => queued,
        Err(error) => {
            // A voice change may already have stopped the old queue.
            let _ = update_tray(hwnd, state);
            return Err(error);
        }
    };
    if state.playback.is_none() && SetTimer(hwnd, ID_TIMER_CHECK, 100, None) == 0 {
        let error = Error::from_win32();
        let _ = state.voices[selected].purge();
        let _ = update_tray(hwnd, state);
        return Err(error);
    }
    if kind == SpeechKind::Reading && state.voices[selected].natural {
        playback.resume_text = Some(processed);
    }
    state.voice_idx = selected;
    state.playback = Some(playback);
    state.speech.begin(kind, Instant::now());
    update_tray(hwnd, state)
}

unsafe fn update_tray(hwnd: HWND, state: &AppState) -> Result<()> {
    if let (Some(menu), Some(icons)) = (state.open_menu, &state.menu_icons) {
        update_read_menu_item(
            menu,
            state.speech.read_action(),
            icons,
            state.active_hotkeys(),
        )?;
        update_setting_items(
            menu,
            SPEEDS[state.speed_idx].label,
            &state.voices[state.voice_idx].name,
            state.active_hotkeys(),
        )?;
        let _ = DrawMenuBar(hwnd);
    }
    let mut nid = get_nid(hwnd);
    nid.uFlags = NIF_ICON | NIF_TIP;
    apply_tray_appearance(&mut nid, state);
    Shell_NotifyIconW(NIM_MODIFY, &nid).ok()
}

unsafe fn init_tray(hwnd: HWND, state: &AppState) -> Result<()> {
    let mut nid = get_nid(hwnd);
    nid.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP;
    nid.uCallbackMessage = WM_TRAY_ICON;
    apply_tray_appearance(&mut nid, state);
    Shell_NotifyIconW(NIM_ADD, &nid).ok()
}

fn apply_tray_appearance(nid: &mut NOTIFYICONDATAW, state: &AppState) {
    nid.hIcon = if state.speech.is_active() {
        state.active_icon
    } else {
        state.idle_icon
    };
    let status = if state.speech.is_active() {
        "Speaking"
    } else {
        "Ready"
    };
    let voice = &state.voices[state.voice_idx].name;
    let speed = SPEEDS[state.speed_idx].label;
    set_tray_tip(nid, &format!("Voxi · {status}\n{voice} · {speed}"));
}

fn set_tray_tip(nid: &mut NOTIFYICONDATAW, tip: &str) {
    nid.szTip.fill(0);
    let max_length = nid.szTip.len().saturating_sub(1);
    for (destination, source) in nid
        .szTip
        .iter_mut()
        .take(max_length)
        .zip(tip.encode_utf16())
    {
        *destination = source;
    }
}

fn get_nid(hwnd: HWND) -> NOTIFYICONDATAW {
    NOTIFYICONDATAW {
        cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: hwnd,
        uID: ID_TRAY_ICON,
        ..Default::default()
    }
}

unsafe fn show_context_menu(hwnd: HWND) -> Result<()> {
    let mut point = POINT::default();
    GetCursorPos(&mut point)?;
    let menu = with_state(|state| -> Result<Option<MenuGuard>> {
        if state.open_menu.is_some() {
            return Ok(None);
        }
        let _ = refresh_speech_state(hwnd, state);
        // Rasterize once on first use. Keep the GDI handles alive until every
        // menu referencing them has been destroyed.
        let keys = state.active_hotkeys();
        let icons = match &mut state.menu_icons {
            Some(icons) => icons,
            slot => slot.insert(menu_icons::MenuIcons::new()?),
        };
        let menu = create_context_menu(
            icons,
            state.speech.read_action(),
            SPEEDS[state.speed_idx].label,
            &state.voices[state.voice_idx].name,
            state.filter_options,
            keys,
        )?;
        state.open_menu = Some(menu.0);
        Ok(Some(menu))
    })
    .transpose()?
    .flatten();
    let Some(menu) = menu else { return Ok(()) };
    // TrackPopupMenu pumps messages. Release the state borrow first.
    let _ = SetForegroundWindow(hwnd);
    let command = TrackPopupMenu(
        menu.0,
        TPM_BOTTOMALIGN | TPM_LEFTALIGN | TPM_RIGHTBUTTON | TPM_RETURNCMD | TPM_NONOTIFY,
        point.x,
        point.y,
        0,
        hwnd,
        None,
    )
    .0 as usize;
    with_state(|state| state.open_menu = None);
    // With TPM_RETURNCMD, zero means dismissal, not a failed action.
    if command != 0 {
        PostMessageW(hwnd, WM_COMMAND, WPARAM(command), LPARAM(0))?;
    }
    PostMessageW(hwnd, WM_NULL, WPARAM(0), LPARAM(0))?;
    Ok(())
}

fn friendly_voice_name(full_name: &str) -> String {
    let trimmed = full_name.trim();
    if let Some(microsoft_name) = trimmed.strip_prefix("Microsoft ") {
        let short_name = microsoft_name
            .split(|character: char| character.is_whitespace() || character == '(')
            .next()
            .unwrap_or("Voice")
            .trim_matches(|character: char| !character.is_alphanumeric());
        return short_name.to_owned();
    }

    let base_name = trimmed
        .split(" - ")
        .next()
        .unwrap_or(trimmed)
        .split(" (")
        .next()
        .unwrap_or(trimmed);
    let mut characters = base_name.chars();
    let shortened: String = characters.by_ref().take(20).collect();
    if characters.next().is_some() {
        format!("{shortened}…")
    } else if shortened.is_empty() {
        "Default".to_owned()
    } else {
        shortened
    }
}

fn report_action_result(
    hwnd: HWND,
    context: &str,
    result: Option<std::result::Result<(), String>>,
) {
    if let Some(Err(error)) = result {
        show_message(
            Some(hwnd),
            "Voxi",
            &format!("{context}.\n\n{error}"),
            MB_OK | MB_ICONERROR,
        );
    }
}

fn show_message(hwnd: Option<HWND>, title: &str, message: &str, style: MESSAGEBOX_STYLE) {
    let title_wide = wide_null(title);
    let message_wide = wide_null(message);

    unsafe {
        MessageBoxW(
            hwnd.unwrap_or_default(),
            PCWSTR(message_wide.as_ptr()),
            PCWSTR(title_wide.as_ptr()),
            style,
        );
    }
}

fn wide_null(value: &str) -> Vec<u16> {
    value.encode_utf16().chain(std::iter::once(0)).collect()
}

fn icon_resource(id: usize) -> PCWSTR {
    PCWSTR(id as *const u16)
}

#[cfg(test)]
mod tests {
    use super::{
        friendly_voice_name, readable_clipboard_text, ReadAction, SpeechActivity, SpeechKind,
        SPEECH_START_GRACE,
    };
    use std::time::{Duration, Instant};

    #[test]
    fn only_continuous_status_failures_expire_a_queue() {
        let start = Instant::now();
        let later = start + super::STATUS_ERROR_GRACE;
        let mut activity = SpeechActivity::default();
        activity.begin(SpeechKind::Reading, start);
        assert!(!activity.status_failed(start));
        assert!(!activity.observe(true, false, later));
        assert!(!activity.status_failed(later));
        assert!(activity.status_failed(later + super::STATUS_ERROR_GRACE));
        activity.begin(SpeechKind::Reading, later + super::STATUS_ERROR_GRACE);
        assert!(!activity.status_failed(later + super::STATUS_ERROR_GRACE));
        assert!(activity.observe(true, true, later + super::STATUS_ERROR_GRACE));
        assert!(!activity.status_failed(later + super::STATUS_ERROR_GRACE));
    }

    #[test]
    fn pending_speech_does_not_immediately_return_to_idle() {
        let started_at = Instant::now();
        let mut activity = SpeechActivity::default();
        activity.begin(SpeechKind::Reading, started_at);

        assert!(!activity.observe(false, false, started_at + Duration::from_millis(100)));
        assert!(activity.is_active());
        assert!(activity.observe(false, false, started_at + SPEECH_START_GRACE));
        assert!(!activity.is_active());
    }

    #[test]
    fn observed_speech_returns_to_idle_when_sapi_finishes() {
        let started_at = Instant::now();
        let mut activity = SpeechActivity::default();
        activity.begin(SpeechKind::Reading, started_at);

        assert!(!activity.observe(true, false, started_at + Duration::from_millis(100)));
        assert!(activity.is_active());
        assert!(activity.observe(false, false, started_at + Duration::from_millis(200)));
        assert!(!activity.is_active());
    }

    #[test]
    fn silent_tail_is_idle_even_while_the_audio_device_is_running() {
        let started_at = Instant::now();
        let mut activity = SpeechActivity::default();
        activity.begin(SpeechKind::Reading, started_at);
        assert!(!activity.observe(true, false, started_at + Duration::from_millis(100)));
        assert!(activity.observe(true, true, started_at + Duration::from_millis(200)));
        assert!(!activity.is_active());
        assert!(!activity.observe(true, true, started_at + Duration::from_millis(300)));
        assert!(!activity.is_active());

        // A speed announcement or new reading can immediately replace the tail.
        activity.begin(
            SpeechKind::Announcement,
            started_at + Duration::from_millis(400),
        );
        assert!(activity.is_active());
        assert!(!activity.observe(true, false, started_at + Duration::from_millis(500)));
        assert!(activity.is_active());
    }

    #[test]
    fn short_speech_can_reach_the_tail_before_the_first_status_poll() {
        let started_at = Instant::now();
        let mut activity = SpeechActivity::default();
        activity.begin(SpeechKind::Reading, started_at);
        assert!(activity.observe(true, true, started_at + Duration::from_millis(100)));
        assert!(!activity.is_active());
    }

    #[test]
    fn rapid_speed_announcements_are_replaceable_not_resumable() {
        let started_at = Instant::now();
        let mut activity = SpeechActivity::default();
        for press in 0..30 {
            let now = started_at + Duration::from_millis(press * 40);
            activity.begin(SpeechKind::Announcement, now);
            assert!(activity.is_active());
            assert!(!activity.is_reading());
            activity.observe(true, false, now + Duration::from_millis(10));
            assert!(!activity.is_reading());
        }
    }

    #[test]
    fn only_reading_content_is_resumed_when_speed_changes() {
        let now = Instant::now();
        let mut activity = SpeechActivity::default();
        activity.begin(SpeechKind::Reading, now);
        assert!(activity.is_reading());
        activity.observe(true, false, now + Duration::from_millis(100));
        assert!(activity.is_reading());
        activity.observe(true, true, now + Duration::from_millis(200));
        assert!(!activity.is_reading());
        activity.begin(SpeechKind::Announcement, now + Duration::from_millis(300));
        assert!(!activity.is_reading());
    }

    #[test]
    fn read_action_tracks_pending_speech_and_returns_to_read_during_the_tail() {
        let now = Instant::now();
        let mut activity = SpeechActivity::default();
        assert_eq!(activity.read_action(), ReadAction::Read);
        activity.begin(SpeechKind::Reading, now);
        assert_eq!(activity.read_action(), ReadAction::Stop);
        activity.observe(true, false, now + Duration::from_millis(100));
        assert_eq!(activity.read_action(), ReadAction::Stop);
        activity.observe(true, true, now + Duration::from_millis(200));
        assert_eq!(activity.read_action(), ReadAction::Read);
        activity.begin(SpeechKind::Announcement, now + Duration::from_millis(300));
        assert_eq!(activity.read_action(), ReadAction::Stop);
        activity.stop();
        assert_eq!(activity.read_action(), ReadAction::Read);
    }

    #[test]
    fn microsoft_voice_names_are_compact() {
        assert_eq!(friendly_voice_name("Microsoft Ava Online (Natural)"), "Ava");
        assert_eq!(friendly_voice_name("Microsoft Eva Mobile"), "Eva");
        assert_eq!(
            friendly_voice_name("Microsoft Guy(Natural) - English (United States)"),
            "Guy"
        );
    }

    #[test]
    fn non_text_clipboard_content_is_a_silent_no_op() {
        assert!(
            readable_clipboard_text(Err(arboard::Error::ContentNotAvailable))
                .expect("non-text clipboard content should not be an error")
                .is_none()
        );
    }

    #[test]
    fn other_long_voice_names_are_truncated() {
        assert_eq!(
            friendly_voice_name("Acme Extremely Long Voice Name - English"),
            "Acme Extremely Long …"
        );
    }
}
