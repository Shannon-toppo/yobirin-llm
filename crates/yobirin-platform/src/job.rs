//! ジョブオブジェクト。`JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE` を付けておくと、
//! ジョブのハンドルが最後に閉じられたとき（アプリの正常終了・異常終了のどちらでも）
//! OS がジョブ内のプロセスをすべて終了させる。

use std::io;

/// アプリが生きている間ずっと持っておくジョブ。drop するとジョブ内のプロセスが終了する。
pub struct Job {
    #[cfg(windows)]
    handle: windows_sys::Win32::Foundation::HANDLE,
}

// HANDLE はスレッド間で共有してよい（ジョブの操作はスレッドセーフ）。
unsafe impl Send for Job {}
unsafe impl Sync for Job {}

#[cfg(windows)]
impl Job {
    /// KILL_ON_JOB_CLOSE 付きの名前のないジョブを作る。
    pub fn new_kill_on_close() -> io::Result<Self> {
        use windows_sys::Win32::System::JobObjects::{
            CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
            JobObjectExtendedLimitInformation, SetInformationJobObject,
        };
        unsafe {
            let handle = CreateJobObjectW(std::ptr::null(), std::ptr::null());
            if handle.is_null() {
                return Err(io::Error::last_os_error());
            }
            let job = Job { handle };
            let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
            info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            let ok = SetInformationJobObject(
                job.handle,
                JobObjectExtendedLimitInformation,
                &info as *const _ as *const core::ffi::c_void,
                std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            );
            if ok == 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(job)
        }
    }

    /// 起動済みのプロセスをジョブに入れる。
    pub fn assign(&self, child: &tokio::process::Child) -> io::Result<()> {
        use windows_sys::Win32::System::JobObjects::AssignProcessToJobObject;
        let raw = child
            .raw_handle()
            .ok_or_else(|| io::Error::other("プロセスはすでに終了しています"))?;
        let ok = unsafe { AssignProcessToJobObject(self.handle, raw as _) };
        if ok == 0 { Err(io::Error::last_os_error()) } else { Ok(()) }
    }
}

#[cfg(windows)]
impl Drop for Job {
    fn drop(&mut self) {
        unsafe {
            windows_sys::Win32::Foundation::CloseHandle(self.handle);
        }
    }
}

#[cfg(not(windows))]
impl Job {
    pub fn new_kill_on_close() -> io::Result<Self> {
        Ok(Job {})
    }
    pub fn assign(&self, _child: &tokio::process::Child) -> io::Result<()> {
        Ok(())
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;

    /// ジョブを drop すると、中のプロセスが終了することを確かめる。
    #[tokio::test]
    async fn dropping_job_kills_child() {
        let job = Job::new_kill_on_close().unwrap();
        let mut cmd = crate::hidden_command("cmd.exe");
        cmd.args(["/c", "ping -n 30 127.0.0.1 >nul"]).kill_on_drop(false);
        let mut child = cmd.spawn().unwrap();
        job.assign(&child).unwrap();
        assert!(child.try_wait().unwrap().is_none());
        drop(job);
        // ping は 30 秒かかるので、5 秒以内に終われば「ジョブを閉じたから終了した」と言える。
        // （KILL_ON_JOB_CLOSE で終了させられたプロセスの終了コードは 0 になるので、終了コードでは判定しない）
        tokio::time::timeout(std::time::Duration::from_secs(5), child.wait())
            .await
            .expect("ジョブを閉じたらプロセスが終了するはず")
            .unwrap();
    }
}
