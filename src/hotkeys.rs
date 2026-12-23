use windows::core::HRESULT;
use windows::Win32::Foundation::{ERROR_HOTKEY_ALREADY_REGISTERED, HWND};
use windows::Win32::UI::Input::KeyboardAndMouse::*;

pub(crate) const HK_READ: i32 = 1;
pub(crate) const HK_SPEED: i32 = 2;
pub(crate) const HK_VOICE: i32 = 3;
pub(crate) const HK_EXIT: i32 = 4;
const ACTIONS: [i32; 4] = [HK_READ, HK_SPEED, HK_VOICE, HK_EXIT];

// Unassigned virtual key, the same menu mask key AutoHotkey uses by default.
const VK_MENU_MASK: VIRTUAL_KEY = VIRTUAL_KEY(0xE8);

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) enum Modifier {
    #[default]
    Alt,
    CtrlAlt,
    CtrlShift,
}

impl Modifier {
    pub(crate) const ALL: [Self; 3] = [Self::Alt, Self::CtrlAlt, Self::CtrlShift];

    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Alt => "Alt",
            Self::CtrlAlt => "Ctrl+Alt",
            Self::CtrlShift => "Ctrl+Shift",
        }
    }

    pub(crate) fn from_label(value: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|modifier| modifier.label().eq_ignore_ascii_case(value.trim()))
    }

    fn flags(self) -> HOT_KEY_MODIFIERS {
        let keys = match self {
            Self::Alt => MOD_ALT,
            Self::CtrlAlt => MOD_CONTROL | MOD_ALT,
            Self::CtrlShift => MOD_CONTROL | MOD_SHIFT,
        };
        keys | MOD_NOREPEAT
    }

    // Disjoint IDs let two presets coexist during a switch.
    fn id(self, action: i32) -> i32 {
        self as i32 * ACTIONS.len() as i32 + action
    }
}

// A WM_HOTKEY from the previous preset may still be in the message queue.
pub(crate) fn action(active: Option<Modifier>, id: i32) -> Option<i32> {
    let current = active?;
    ACTIONS.into_iter().find(|&key| current.id(key) == id)
}

pub(crate) unsafe fn switch(
    hwnd: HWND,
    active: Option<Modifier>,
    next: Modifier,
) -> Result<(), String> {
    switch_with(
        active,
        next,
        |id, key| RegisterHotKey(hwnd, id, next.flags(), key),
        |id| {
            let _ = UnregisterHotKey(hwnd, id);
        },
    )
}

fn switch_with(
    active: Option<Modifier>,
    next: Modifier,
    mut register: impl FnMut(i32, u32) -> windows::core::Result<()>,
    mut release: impl FnMut(i32),
) -> Result<(), String> {
    if active == Some(next) {
        return Ok(());
    }
    for (index, key) in ACTIONS.into_iter().enumerate() {
        if let Err(error) = register(next.id(key), u32::from(b'1') + index as u32) {
            for &registered in &ACTIONS[..index] {
                release(next.id(registered));
            }
            let chord = format!("{}+{}", next.label(), index + 1);
            return Err(
                if error.code() == HRESULT::from_win32(ERROR_HOTKEY_ALREADY_REGISTERED.0) {
                    format!("{chord} is already in use.")
                } else {
                    format!("Could not register {chord}. {error}")
                },
            );
        }
    }
    if let Some(old) = active {
        for key in ACTIONS {
            release(old.id(key));
        }
    }
    Ok(())
}

pub(crate) unsafe fn unregister(hwnd: HWND, current: Modifier) {
    for key in ACTIONS {
        let _ = UnregisterHotKey(hwnd, current.id(key));
    }
}

// RegisterHotKey swallows the 1-4 key, so the foreground app sees a bare Alt tap and
// activates its menu bar when Alt is released. Tapping an unassigned key while Alt is
// still held turns that into an Alt chord, which leaves the menu alone.
pub(crate) fn mask_alt_menu() {
    unsafe {
        if GetAsyncKeyState(VK_MENU.0 as i32) >= 0 {
            return;
        }
        let key = |flags| INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: VK_MENU_MASK,
                    dwFlags: flags,
                    ..Default::default()
                },
            },
        };
        let inputs = [key(KEYBD_EVENT_FLAGS(0)), key(KEYEVENTF_KEYUP)];
        SendInput(&inputs, std::mem::size_of::<INPUT>() as i32);
    }
}

#[cfg(test)]
mod tests {
    use super::Modifier::*;
    use super::*;
    use windows::Win32::Foundation::E_ACCESSDENIED;

    #[test]
    fn labels_round_trip_and_only_active_ids_dispatch() {
        for modifier in Modifier::ALL {
            assert_eq!(Modifier::from_label(modifier.label()), Some(modifier));
            for key in ACTIONS {
                let id = modifier.id(key);
                assert_eq!(action(None, id), None);
                for active in Modifier::ALL {
                    assert_eq!(
                        action(Some(active), id),
                        (active == modifier).then_some(key)
                    );
                }
            }
        }
        assert_eq!(Modifier::from_label(" ctrl+alt "), Some(CtrlAlt));
        assert_eq!(Modifier::from_label("Shift+Alt"), None);
        assert_eq!(action(Some(Alt), i32::MIN), None);
    }

    #[test]
    fn conflict_releases_only_newly_registered_keys() {
        let mut released = Vec::new();
        let error = switch_with(
            Some(Alt),
            CtrlAlt,
            |_, key| {
                if key == 0x33 {
                    Err(HRESULT::from_win32(ERROR_HOTKEY_ALREADY_REGISTERED.0).into())
                } else {
                    Ok(())
                }
            },
            |id| released.push(id),
        )
        .unwrap_err();
        assert_eq!(error, "Ctrl+Alt+3 is already in use.");
        assert_eq!(released, [CtrlAlt.id(HK_READ), CtrlAlt.id(HK_SPEED)]);
    }

    #[test]
    fn retry_then_switch_keeps_old_keys_until_all_new_keys_work() {
        use std::cell::Cell;

        let error =
            switch_with(None, Alt, |_, _| Err(E_ACCESSDENIED.into()), |_| panic!()).unwrap_err();
        assert!(error.starts_with("Could not register Alt+1."));
        let mut keys = Vec::new();
        switch_with(
            None,
            Alt,
            |_, key| {
                keys.push(key);
                Ok(())
            },
            |_| panic!(),
        )
        .unwrap();
        assert_eq!(keys, [0x31, 0x32, 0x33, 0x34]);
        switch_with(Some(Alt), Alt, |_, _| panic!(), |_| panic!()).unwrap();

        let count = Cell::new(0);
        let mut released = Vec::new();
        switch_with(
            Some(Alt),
            CtrlShift,
            |id, _| {
                assert!(action(Some(CtrlShift), id).is_some());
                count.set(count.get() + 1);
                Ok(())
            },
            |id| {
                assert_eq!(count.get(), 4);
                released.push(id);
            },
        )
        .unwrap();
        assert_eq!(released, ACTIONS.map(|key| Alt.id(key)));
    }
}
