//! The adapter reads two process-independent flags during enumeration.
//! Publish them together. Never delete a tree, edit a pre-existing key, or
//! commit a cleanup if another application changed the adapter configuration.
use std::ptr::null_mut;
use windows::core::{w, Error, Result, PCWSTR, PWSTR};
use windows::Win32::Foundation::{CloseHandle, E_FAIL, HANDLE};
use windows::Win32::Storage::FileSystem::{CommitTransaction, CreateTransaction};
use windows::Win32::System::Registry::*;

const ROOT: PCWSTR = w!("Software\\NaturalVoiceSAPIAdapter");
const ENUMERATOR: PCWSTR = w!("Enumerator");
const FLAGS: [PCWSTR; 3] = [
    w!("NoEdgeVoices"),
    w!("NoAzureVoices"),
    w!("VoxiTemporaryConfiguration"),
];

struct Transaction(HANDLE);

impl Transaction {
    unsafe fn new() -> Result<Self> {
        CreateTransaction(null_mut(), null_mut(), 0, 0, 0, 0, None).map(Self)
    }

    unsafe fn open(&self, parent: HKEY, name: PCWSTR) -> Result<Key> {
        let mut key = HKEY::default();
        RegOpenKeyTransactedW(parent, name, 0, KEY_READ, &mut key, self.0, None)?;
        Ok(Key(key))
    }

    unsafe fn create(&self, parent: HKEY, name: PCWSTR) -> Result<(Key, bool)> {
        let mut key = HKEY::default();
        let mut disposition = REG_CREATE_KEY_DISPOSITION::default();
        RegCreateKeyTransactedW(
            parent,
            name,
            0,
            None,
            REG_OPTION_VOLATILE,
            KEY_READ | KEY_WRITE,
            None,
            &mut key,
            Some(&mut disposition),
            self.0,
            None,
        )?;
        Ok((Key(key), disposition == REG_CREATED_NEW_KEY))
    }

    unsafe fn prepare(&self, path: PCWSTR) -> Result<bool> {
        let (root, created) = self.create(HKEY_CURRENT_USER, path)?;
        if created {
            let (enumerator, new) = self.create(root.0, ENUMERATOR)?;
            if new {
                for flag in FLAGS {
                    RegSetValueExW(enumerator.0, flag, 0, REG_DWORD, Some(&1u32.to_le_bytes()))?;
                }
                return Ok(true);
            }
        } else if self.matches(&root)? {
            // An interrupted Voxi left a usable volatile configuration.
            // Borrow it read-only. This instance did not create it.
            return Ok(false);
        }
        Err(Error::new(
            E_FAIL,
            "Existing voice configuration left untouched.".into(),
        ))
    }

    unsafe fn matches(&self, root: &Key) -> Result<bool> {
        if root.counts()? != (1, 0) {
            return Ok(false);
        }
        let enumerator = self.open(root.0, ENUMERATOR)?;
        if enumerator.counts()? != (0, FLAGS.len() as u32) {
            return Ok(false);
        }
        for flag in FLAGS {
            let mut kind = REG_VALUE_TYPE::default();
            let mut bytes = [0u8; 4];
            let mut size = bytes.len() as u32;
            RegQueryValueExW(
                enumerator.0,
                flag,
                None,
                Some(&mut kind),
                Some(bytes.as_mut_ptr()),
                Some(&mut size),
            )?;
            if kind != REG_DWORD || size != 4 || u32::from_le_bytes(bytes) != 1 {
                return Ok(false);
            }
        }
        Ok(true)
    }

    unsafe fn remove(&self, path: PCWSTR) -> Result<bool> {
        let root = self.open(HKEY_CURRENT_USER, path)?;
        if !self.matches(&root)? {
            return Ok(false);
        }
        RegDeleteKeyTransactedW(root.0, ENUMERATOR, 0, 0, self.0, None)?;
        drop(root);
        RegDeleteKeyTransactedW(HKEY_CURRENT_USER, path, 0, 0, self.0, None)?;
        Ok(true)
    }
}

impl Drop for Transaction {
    fn drop(&mut self) {
        // Closing the last handle rolls back uncommitted changes.
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

struct Key(HKEY);

impl Key {
    unsafe fn counts(&self) -> Result<(u32, u32)> {
        let (mut keys, mut values) = (0, 0);
        RegQueryInfoKeyW(
            self.0,
            PWSTR::null(),
            None,
            None,
            Some(&mut keys),
            None,
            None,
            Some(&mut values),
            None,
            None,
            None,
            None,
        )?;
        Ok((keys, values))
    }
}

impl Drop for Key {
    fn drop(&mut self) {
        unsafe {
            let _ = RegCloseKey(self.0);
        }
    }
}

pub(super) struct AdapterConfig {
    created: bool,
}

impl AdapterConfig {
    pub(super) unsafe fn create() -> Result<Self> {
        let tx = Transaction::new()?;
        let created = tx.prepare(ROOT)?;
        if created {
            CommitTransaction(tx.0)?;
        }
        Ok(Self { created })
    }

    unsafe fn cleanup(&self) -> Result<()> {
        let tx = Transaction::new()?;
        if tx.remove(ROOT)? {
            CommitTransaction(tx.0)?;
        }
        Ok(())
    }
}

impl Drop for AdapterConfig {
    fn drop(&mut self) {
        if self.created {
            unsafe {
                let _ = self.cleanup();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Exercise Windows' actual registry semantics in transactions that never
    // commit. No adapter configuration or user preferences are touched.
    #[test]
    fn clean_config_is_borrowed_then_only_an_exact_match_can_be_removed() {
        unsafe {
            let tx = Transaction::new().unwrap();
            let path = w!("Software\\Voxi.Test.Cleanup");
            assert!(tx.prepare(path).unwrap());
            assert!(!tx.prepare(path).unwrap());
            assert!(tx.remove(path).unwrap());
        }
    }

    #[test]
    fn leave_partial_shared_or_modified_configuration_alone() {
        unsafe {
            for change in 0..6 {
                let tx = Transaction::new().unwrap();
                let path = w!("Software\\Voxi.Test.Conflict");
                if change != 0 {
                    assert!(tx.prepare(path).unwrap());
                }
                let (root, _) = tx.create(HKEY_CURRENT_USER, path).unwrap();
                let (child, _) = tx.create(root.0, ENUMERATOR).unwrap();
                let bytes = 1u32.to_le_bytes();
                match change {
                    0 => (),
                    1 => RegSetValueExW(root.0, w!("Custom"), 0, REG_DWORD, Some(&bytes)).unwrap(),
                    2 => RegSetValueExW(child.0, w!("Extra"), 0, REG_DWORD, Some(&bytes)).unwrap(),
                    3 => RegSetValueExW(child.0, FLAGS[2], 0, REG_BINARY, Some(&bytes)).unwrap(),
                    4 => RegSetValueExW(child.0, FLAGS[0], 0, REG_DWORD, Some(&[0; 4])).unwrap(),
                    _ => {
                        tx.create(root.0, w!("UserData")).unwrap();
                    }
                }
                assert!(tx.prepare(path).is_err());
                assert!(!tx.remove(path).unwrap());
                assert_eq!(tx.open(root.0, ENUMERATOR).unwrap().counts().unwrap().0, 0);
            }
        }
    }
}
