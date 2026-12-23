use crate::hotkeys::{Modifier, HK_EXIT, HK_READ, HK_SPEED, HK_VOICE};
use crate::{menu_icons, text, wide_null};
use windows::core::{Result, PCWSTR, PWSTR};
use windows::Win32::UI::WindowsAndMessaging::*;

pub(super) const IDM_READ: usize = 2000;
pub(super) const IDM_NEXT_SPEED: usize = 2001;
pub(super) const IDM_NEXT_VOICE: usize = 2002;
pub(super) const IDM_EXIT: usize = 2003;
pub(super) const IDM_STOP: usize = 2004;
pub(super) const IDM_FILTER_ALL: usize = 2005;
pub(super) const IDM_FILTER_NONE: usize = 2006;
pub(super) const IDM_FILTER_CLEANUP: usize = 2007;
pub(super) const IDM_FILTER_PRONUNCIATION: usize = 2008;
pub(super) const IDM_FILTER_ABBREVIATIONS: usize = 2009;
pub(super) const IDM_FILTER_EMOJI: usize = 2010;
pub(super) const IDM_EDIT_WORDS: usize = 2011;
pub(super) const IDM_HOTKEYS_FIRST: usize = 2020;
// Filters & Hotkeys sit above the separator.
const FILTER_MENU_POSITION: u32 = 0;
const HOTKEY_MENU_POSITION: u32 = 1;
const READ_MENU_POSITION: u32 = 3;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ReadAction {
    Read,
    Stop,
}

impl ReadAction {
    fn menu_item(self, keys: Option<Modifier>) -> (usize, String) {
        match self {
            Self::Read => (IDM_READ, shortcut("Read", keys, HK_READ)),
            Self::Stop => (IDM_STOP, shortcut("Stop", keys, HK_READ)),
        }
    }
}

pub(super) struct MenuGuard(pub(super) HMENU);

impl Drop for MenuGuard {
    fn drop(&mut self) {
        unsafe {
            let _ = DestroyMenu(self.0);
        }
    }
}

pub(super) unsafe fn update_read_menu_item(
    menu: HMENU,
    action: ReadAction,
    icons: &menu_icons::MenuIcons,
    keys: Option<Modifier>,
) -> Result<()> {
    let (command, label) = action.menu_item(keys);
    let mut text = wide_null(&label);
    SetMenuItemInfoW(
        menu,
        READ_MENU_POSITION,
        true,
        &MENUITEMINFOW {
            cbSize: std::mem::size_of::<MENUITEMINFOW>() as u32,
            fMask: MIIM_STRING | MIIM_ID | MIIM_BITMAP,
            wID: command as u32,
            dwTypeData: PWSTR(text.as_mut_ptr()),
            hbmpItem: icons.read_bitmap(action == ReadAction::Stop),
            ..Default::default()
        },
    )
}

fn shortcut(label: &str, modifier: Option<Modifier>, number: i32) -> String {
    match modifier {
        Some(keys) => format!("{label}\t{}+{number}", keys.label()),
        None => label.to_owned(),
    }
}

fn setting_labels(speed: &str, voice: &str, keys: Option<Modifier>) -> [(usize, String); 2] {
    [
        (
            IDM_NEXT_SPEED,
            shortcut(&format!("Speed ({speed})"), keys, HK_SPEED),
        ),
        (
            IDM_NEXT_VOICE,
            shortcut(
                &format!("Voice ({})", voice.replace('&', "&&")),
                keys,
                HK_VOICE,
            ),
        ),
    ]
}

pub(super) unsafe fn update_setting_items(
    menu: HMENU,
    speed: &str,
    voice: &str,
    keys: Option<Modifier>,
) -> Result<()> {
    for (id, label) in setting_labels(speed, voice, keys) {
        let mut text = wide_null(&label);
        SetMenuItemInfoW(
            menu,
            id as u32,
            false,
            &MENUITEMINFOW {
                cbSize: std::mem::size_of::<MENUITEMINFOW>() as u32,
                fMask: MIIM_STRING,
                dwTypeData: PWSTR(text.as_mut_ptr()),
                ..Default::default()
            },
        )?;
    }
    Ok(())
}

unsafe fn append_submenu(parent: HMENU, label: &str, submenu: MenuGuard) -> Result<()> {
    let text = wide_null(label);
    let handle = submenu.0;
    AppendMenuW(parent, MF_POPUP, handle.0 as usize, PCWSTR(text.as_ptr()))?;
    // Only a successful append transfers ownership to the parent.
    std::mem::forget(submenu);
    Ok(())
}

pub(super) unsafe fn create_context_menu(
    icons: &menu_icons::MenuIcons,
    read_action: ReadAction,
    speed: &str,
    voice: &str,
    filters: text::FilterOptions,
    keys: Option<Modifier>,
) -> Result<MenuGuard> {
    let menu = MenuGuard(CreatePopupMenu()?);
    append_submenu(
        menu.0,
        &format!("Filters ({})", filters.label()),
        create_filter_menu(filters)?,
    )?;
    append_submenu(
        menu.0,
        &format!("Hotkeys ({})", keys.map_or("Off", Modifier::label)),
        create_hotkey_menu(keys)?,
    )?;
    AppendMenuW(menu.0, MF_SEPARATOR, 0, None)?;
    let read_item = read_action.menu_item(keys);
    let read_command = read_item.0;
    let items = [read_item]
        .into_iter()
        .chain(setting_labels(speed, voice, keys))
        .chain([(IDM_EXIT, shortcut("Exit", keys, HK_EXIT))]);
    for (id, label) in items {
        let text = wide_null(&label);
        AppendMenuW(menu.0, MF_STRING, id, PCWSTR(text.as_ptr()))?;
    }
    icons.install(
        menu.0,
        [read_command, IDM_NEXT_SPEED, IDM_NEXT_VOICE, IDM_EXIT],
        [FILTER_MENU_POSITION, HOTKEY_MENU_POSITION],
        read_action == ReadAction::Stop,
    )?;
    Ok(menu)
}

unsafe fn create_filter_menu(options: text::FilterOptions) -> Result<MenuGuard> {
    use text::FilterCategory::*;
    create_submenu([
        (
            IDM_FILTER_CLEANUP,
            "Cleanup",
            options.is_enabled(Cleanup),
            false,
        ),
        (
            IDM_FILTER_PRONUNCIATION,
            "Pronunciation",
            options.is_enabled(Pronunciation),
            false,
        ),
        (
            IDM_FILTER_ABBREVIATIONS,
            "Acronyms",
            options.is_enabled(Abbreviations),
            false,
        ),
        (IDM_FILTER_EMOJI, "Emoji", options.is_enabled(Emoji), false),
        (0, "", false, false),
        (
            IDM_FILTER_NONE,
            "None",
            options == text::FilterOptions::NONE,
            true,
        ),
        (
            IDM_FILTER_ALL,
            "All",
            options == text::FilterOptions::ALL,
            true,
        ),
        (0, "", false, false),
        (IDM_EDIT_WORDS, "Edit pronunciations…", false, false),
    ])
}

unsafe fn create_hotkey_menu(current: Option<Modifier>) -> Result<MenuGuard> {
    create_submenu(
        Modifier::ALL
            .into_iter()
            .enumerate()
            .map(|(index, modifier)| {
                (
                    IDM_HOTKEYS_FIRST + index,
                    modifier.label(),
                    Some(modifier) == current,
                    true,
                )
            }),
    )
}

// Command zero is a separator. Presets use radio dots, categories use checks.
unsafe fn create_submenu(
    rows: impl IntoIterator<Item = (usize, &'static str, bool, bool)>,
) -> Result<MenuGuard> {
    let menu = MenuGuard(CreatePopupMenu()?);
    for (id, label, checked, radio) in rows {
        let label = wide_null(label);
        let flags = match (id, checked) {
            (0, _) => MF_SEPARATOR,
            (_, true) => MF_STRING | MF_CHECKED,
            (_, false) => MF_STRING,
        };
        AppendMenuW(menu.0, flags, id, PCWSTR(label.as_ptr()))?;
        if radio {
            SetMenuItemInfoW(
                menu.0,
                id as u32,
                false,
                &MENUITEMINFOW {
                    cbSize: std::mem::size_of::<MENUITEMINFOW>() as u32,
                    fMask: MIIM_FTYPE,
                    fType: MFT_RADIOCHECK,
                    ..Default::default()
                },
            )?;
        }
    }
    Ok(menu)
}

#[cfg(test)]
mod tests {
    use super::ReadAction;

    #[test]
    fn native_menu_updates_label_command_and_icon_together() {
        use super::{create_context_menu, menu_icons, update_read_menu_item, READ_MENU_POSITION};
        use windows::core::PWSTR;
        use windows::Win32::UI::WindowsAndMessaging::*;

        unsafe {
            let icons = menu_icons::MenuIcons::new().unwrap();
            let keys = Some(super::Modifier::CtrlAlt);
            let menu = create_context_menu(
                &icons,
                ReadAction::Read,
                "Mid",
                "Eva",
                crate::text::FilterOptions::ALL,
                keys,
            )
            .unwrap();
            let mut original = MENUITEMINFOW {
                cbSize: std::mem::size_of::<MENUITEMINFOW>() as u32,
                fMask: MIIM_BITMAP,
                ..Default::default()
            };
            GetMenuItemInfoW(menu.0, READ_MENU_POSITION, true, &mut original).unwrap();
            assert_ne!(original.hbmpItem.0, 0);
            assert_ne!(icons.read_bitmap(true), original.hbmpItem);
            for action in [ReadAction::Stop, ReadAction::Read, ReadAction::Stop] {
                update_read_menu_item(menu.0, action, &icons, keys).unwrap();
                let mut text = [0u16; 64];
                let mut item = MENUITEMINFOW {
                    cbSize: std::mem::size_of::<MENUITEMINFOW>() as u32,
                    fMask: MIIM_STRING | MIIM_ID | MIIM_BITMAP,
                    dwTypeData: PWSTR(text.as_mut_ptr()),
                    cch: text.len() as u32,
                    ..Default::default()
                };
                GetMenuItemInfoW(menu.0, READ_MENU_POSITION, true, &mut item).unwrap();
                assert_eq!(item.wID as usize, action.menu_item(keys).0);
                assert_eq!(
                    String::from_utf16_lossy(&text[..item.cch as usize]),
                    action.menu_item(keys).1
                );
                assert!(action.menu_item(keys).1.ends_with("\tCtrl+Alt+1"));
                assert_eq!(item.hbmpItem, icons.read_bitmap(action == ReadAction::Stop));
            }
        }
    }

    #[test]
    fn menu_shows_live_settings_and_reuses_icons_across_openings() {
        use super::{
            create_context_menu, menu_icons, update_setting_items, IDM_NEXT_SPEED, IDM_NEXT_VOICE,
            IDM_STOP,
        };
        use crate::text::FilterOptions;
        use windows::core::PWSTR;
        use windows::Win32::UI::WindowsAndMessaging::*;

        unsafe {
            let icons = menu_icons::MenuIcons::new().unwrap();
            let item = |menu, id| {
                let mut text = [0u16; 80];
                let mut info = MENUITEMINFOW {
                    cbSize: std::mem::size_of::<MENUITEMINFOW>() as u32,
                    fMask: MIIM_STRING | MIIM_BITMAP,
                    dwTypeData: PWSTR(text.as_mut_ptr()),
                    cch: text.len() as u32,
                    ..Default::default()
                };
                GetMenuItemInfoW(menu, id as u32, false, &mut info).unwrap();
                (
                    String::from_utf16(&text[..info.cch as usize]).unwrap(),
                    info.hbmpItem,
                )
            };
            let keys = Some(super::Modifier::Alt);
            let menu = create_context_menu(
                &icons,
                ReadAction::Read,
                "Mid",
                "Eva",
                FilterOptions::ALL,
                keys,
            )
            .unwrap();
            let (speed, bitmap) = item(menu.0, IDM_NEXT_SPEED);
            assert_eq!(speed, "Speed (Mid)\tAlt+2");
            assert_ne!(bitmap.0, 0);
            assert_eq!(item(menu.0, IDM_NEXT_VOICE).0, "Voice (Eva)\tAlt+3");
            update_setting_items(menu.0, "Fast", "Guy", keys).unwrap();
            assert_eq!(
                item(menu.0, IDM_NEXT_SPEED),
                ("Speed (Fast)\tAlt+2".to_owned(), bitmap)
            );
            assert_eq!(item(menu.0, IDM_NEXT_VOICE).0, "Voice (Guy)\tAlt+3");
            drop(menu);
            let menu = create_context_menu(
                &icons,
                ReadAction::Stop,
                "Slow",
                "A&B",
                FilterOptions::NONE,
                keys,
            )
            .unwrap();
            assert_eq!(item(menu.0, IDM_NEXT_SPEED).1, bitmap);
            assert_eq!(item(menu.0, IDM_NEXT_VOICE).0, "Voice (A&&B)\tAlt+3");
            assert_eq!(item(menu.0, IDM_STOP).1, icons.read_bitmap(true));

            let off = create_context_menu(
                &icons,
                ReadAction::Read,
                "Mid",
                "Eva",
                FilterOptions::ALL,
                None,
            )
            .unwrap();
            for command in [
                super::IDM_READ,
                IDM_NEXT_SPEED,
                IDM_NEXT_VOICE,
                super::IDM_EXIT,
            ] {
                let label = item(off.0, command).0;
                assert!(!label.contains('\t') && !label.contains("Alt"));
            }
            let submenu = GetSubMenu(off.0, super::HOTKEY_MENU_POSITION as i32);
            assert_eq!(GetMenuItemCount(submenu), 3);
            for index in 0..3 {
                assert_eq!(
                    GetMenuState(submenu, index, MF_BYPOSITION) & MF_CHECKED.0,
                    0
                );
            }
        }
    }

    #[test]
    fn filter_menu_lists_presets_and_categories_with_checks() {
        use super::{
            create_filter_menu, IDM_FILTER_ALL, IDM_FILTER_CLEANUP, IDM_FILTER_EMOJI,
            IDM_FILTER_NONE,
        };
        use crate::text::{FilterCategory, FilterOptions};
        use windows::Win32::UI::WindowsAndMessaging::*;

        unsafe {
            let custom = FilterOptions::ALL.toggled(FilterCategory::Emoji);
            let menu = create_filter_menu(custom).unwrap();
            assert_eq!(GetMenuItemCount(menu.0), 9);
            let checked =
                |id: usize| GetMenuState(menu.0, id as u32, MF_BYCOMMAND) & MF_CHECKED.0 != 0;
            assert!(!checked(IDM_FILTER_ALL));
            assert!(!checked(IDM_FILTER_NONE));
            assert!(!checked(IDM_FILTER_EMOJI));
            assert_eq!(GetMenuItemID(menu.0, 0) as usize, IDM_FILTER_CLEANUP);
            assert_eq!(GetMenuItemID(menu.0, 6) as usize, IDM_FILTER_ALL);
            assert_eq!(GetMenuItemID(menu.0, 8) as usize, super::IDM_EDIT_WORDS);

            let menu = create_filter_menu(FilterOptions::ALL).unwrap();
            let mut item = MENUITEMINFOW {
                cbSize: std::mem::size_of::<MENUITEMINFOW>() as u32,
                fMask: MIIM_FTYPE | MIIM_STATE,
                ..Default::default()
            };
            GetMenuItemInfoW(menu.0, IDM_FILTER_ALL as u32, false, &mut item).unwrap();
            assert_ne!(item.fType & MFT_RADIOCHECK, MENU_ITEM_TYPE(0));
            assert_ne!(item.fState & MFS_CHECKED, MENU_ITEM_STATE(0));
            let keys = super::create_hotkey_menu(Some(super::Modifier::CtrlShift)).unwrap();
            for (index, modifier) in super::Modifier::ALL.into_iter().enumerate() {
                let id = super::IDM_HOTKEYS_FIRST + index;
                assert_eq!(GetMenuItemID(keys.0, index as i32) as usize, id);
                let selected = GetMenuState(keys.0, id as u32, MF_BYCOMMAND) & MF_CHECKED.0 != 0;
                assert_eq!(selected, modifier == super::Modifier::CtrlShift);
            }
        }
    }
}
