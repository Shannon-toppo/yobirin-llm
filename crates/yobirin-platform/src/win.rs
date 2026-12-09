//! 小さな Windows API のラッパー：二重起動の防止、自動起動（レジストリ）、コンソールへの接続。

use std::io;

/// UTF-16（NUL 終端）に変換する。
pub fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// 名前付き Mutex による二重起動の防止。持っている間だけ有効。
pub struct SingleInstance {
    #[cfg(windows)]
    handle: windows_sys::Win32::Foundation::HANDLE,
}

unsafe impl Send for SingleInstance {}

impl SingleInstance {
    /// すでに同じ名前の Mutex があれば `Ok(None)`（＝別のインスタンスが動いている）。
    #[cfg(windows)]
    pub fn acquire(name: &str) -> io::Result<Option<Self>> {
        use windows_sys::Win32::Foundation::{GetLastError, ERROR_ALREADY_EXISTS};
        use windows_sys::Win32::System::Threading::CreateMutexW;
        let n = wide(name);
        let handle = unsafe { CreateMutexW(std::ptr::null(), 0, n.as_ptr()) };
        if handle.is_null() {
            return Err(io::Error::last_os_error());
        }
        let me = Self { handle };
        if unsafe { GetLastError() } == ERROR_ALREADY_EXISTS {
            return Ok(None); // drop で閉じる
        }
        Ok(Some(me))
    }

    #[cfg(not(windows))]
    pub fn acquire(_name: &str) -> io::Result<Option<Self>> {
        Ok(Some(Self {}))
    }
}

#[cfg(windows)]
impl Drop for SingleInstance {
    fn drop(&mut self) {
        unsafe { windows_sys::Win32::Foundation::CloseHandle(self.handle) };
    }
}

/// Windows 起動時の自動起動（`HKCU\Software\Microsoft\Windows\CurrentVersion\Run`）。
pub mod autostart {
    use super::*;

    const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";

    #[cfg(windows)]
    pub fn is_enabled(value_name: &str) -> bool {
        use windows_sys::Win32::System::Registry::{RegGetValueW, HKEY_CURRENT_USER, RRF_RT_REG_SZ};
        let (k, v) = (wide(RUN_KEY), wide(value_name));
        let mut size = 0u32;
        let r = unsafe {
            RegGetValueW(HKEY_CURRENT_USER, k.as_ptr(), v.as_ptr(), RRF_RT_REG_SZ, std::ptr::null_mut(), std::ptr::null_mut(), &mut size)
        };
        r == 0
    }

    /// 有効にする（`command` は登録するコマンドライン）。
    #[cfg(windows)]
    pub fn enable(value_name: &str, command: &str) -> io::Result<()> {
        use windows_sys::Win32::System::Registry::{RegSetKeyValueW, HKEY_CURRENT_USER, REG_SZ};
        let (k, v, data) = (wide(RUN_KEY), wide(value_name), wide(command));
        let r = unsafe {
            RegSetKeyValueW(HKEY_CURRENT_USER, k.as_ptr(), v.as_ptr(), REG_SZ, data.as_ptr() as _, (data.len() * 2) as u32)
        };
        if r == 0 { Ok(()) } else { Err(io::Error::from_raw_os_error(r as i32)) }
    }

    #[cfg(windows)]
    pub fn disable(value_name: &str) -> io::Result<()> {
        use windows_sys::Win32::System::Registry::{RegDeleteKeyValueW, HKEY_CURRENT_USER};
        let (k, v) = (wide(RUN_KEY), wide(value_name));
        let r = unsafe { RegDeleteKeyValueW(HKEY_CURRENT_USER, k.as_ptr(), v.as_ptr()) };
        // 2 = ERROR_FILE_NOT_FOUND（もともと無い）
        if r == 0 || r == 2 { Ok(()) } else { Err(io::Error::from_raw_os_error(r as i32)) }
    }

    #[cfg(not(windows))]
    pub fn is_enabled(_: &str) -> bool {
        false
    }
    #[cfg(not(windows))]
    pub fn enable(_: &str, _: &str) -> io::Result<()> {
        Ok(())
    }
    #[cfg(not(windows))]
    pub fn disable(_: &str) -> io::Result<()> {
        Ok(())
    }
}

/// GUI サブシステムの exe から、起動元のコンソールに出力をつなぐ（headless モード用）。
pub fn attach_parent_console() {
    #[cfg(windows)]
    unsafe {
        use windows_sys::Win32::System::Console::{AttachConsole, ATTACH_PARENT_PROCESS};
        AttachConsole(ATTACH_PARENT_PROCESS);
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;

    #[test]
    fn single_instance_detects_second() {
        let name = format!("Local\\yobirin-test-{}", std::process::id());
        let first = SingleInstance::acquire(&name).unwrap();
        assert!(first.is_some());
        assert!(SingleInstance::acquire(&name).unwrap().is_none(), "2 つ目は取れない");
        drop(first);
        assert!(SingleInstance::acquire(&name).unwrap().is_some(), "1 つ目を閉じたら取れる");
    }

    #[test]
    fn autostart_roundtrip_with_test_value() {
        let name = format!("yobirin-test-{}", std::process::id());
        assert!(!autostart::is_enabled(&name));
        autostart::enable(&name, "\"C:\\x.exe\"").unwrap();
        assert!(autostart::is_enabled(&name));
        autostart::disable(&name).unwrap();
        assert!(!autostart::is_enabled(&name));
        autostart::disable(&name).unwrap(); // 無くてもエラーにしない
    }
}
