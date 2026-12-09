//! Windows 固有の処理をまとめる（SPEC 2.1）。
//!
//! - [`Job`]：子プロセスをジョブオブジェクトに入れ、アプリが落ちても一緒に終了させる
//! - [`hidden_command`]：コンソール画面を出さない子プロセスの `Command`
//! - [`free_local_port`]：127.0.0.1 の空きポート

use std::io;
use std::net::TcpListener;

pub mod job;
pub mod win;
pub use job::Job;
pub use win::{attach_parent_console, autostart, menu_theme, open_file_dialog, wide, SingleInstance};

/// コンソール画面を出さずに子プロセスを起動するための `tokio::process::Command` を作る。
pub fn hidden_command(program: impl AsRef<std::ffi::OsStr>) -> tokio::process::Command {
    #[allow(unused_mut)]
    let mut cmd = tokio::process::Command::new(program);
    #[cfg(windows)]
    {
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    cmd.kill_on_drop(true);
    cmd
}

/// 127.0.0.1 の空きポートを OS に割り当ててもらう。
/// 返したあとで別のプロセスに取られる可能性はある（呼び出し側で起動失敗時にやり直す）。
pub fn free_local_port() -> io::Result<u16> {
    let l = TcpListener::bind(("127.0.0.1", 0))?;
    Ok(l.local_addr()?.port())
}

#[cfg(test)]
mod tests {
    #[test]
    fn free_port_is_nonzero_and_bindable() {
        let p = super::free_local_port().unwrap();
        assert_ne!(p, 0);
        std::net::TcpListener::bind(("127.0.0.1", p)).unwrap();
    }
}
