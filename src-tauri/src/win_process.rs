use std::ffi::OsStr;
use std::process::Command;

/// Spawn a helper process without a console window on Windows.
pub fn sys_cmd(program: impl AsRef<OsStr>) -> Command {
    #[allow(unused_mut)]
    let cmd = Command::new(program);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x08000000;
        let mut cmd = cmd;
        cmd.creation_flags(CREATE_NO_WINDOW);
        return cmd;
    }
    #[cfg(not(windows))]
    cmd
}

/// 解码命令行程序输出：Windows 控制台程序（net/taskkill/sc 等）按 OEM 代码页输出（中文系统为 GBK），
/// 直接按 UTF-8 读取会乱码。先尝试 UTF-8，失败时回退到系统 OEM 代码页。
pub fn decode_console_output(bytes: &[u8]) -> String {
    if bytes.is_empty() {
        return String::new();
    }
    if let Ok(s) = std::str::from_utf8(bytes) {
        return s.to_string();
    }
    #[cfg(windows)]
    {
        extern "system" {
            fn MultiByteToWideChar(
                code_page: u32,
                dw_flags: u32,
                lp_multi_byte_str: *const u8,
                cb_multi_byte: i32,
                lp_wide_char_str: *mut u16,
                cch_wide_char: i32,
            ) -> i32;
        }
        const CP_OEMCP: u32 = 1;
        unsafe {
            let needed = MultiByteToWideChar(
                CP_OEMCP,
                0,
                bytes.as_ptr(),
                bytes.len() as i32,
                std::ptr::null_mut(),
                0,
            );
            if needed <= 0 {
                return String::from_utf8_lossy(bytes).into_owned();
            }
            let mut buf = vec![0u16; needed as usize];
            let written = MultiByteToWideChar(
                CP_OEMCP,
                0,
                bytes.as_ptr(),
                bytes.len() as i32,
                buf.as_mut_ptr(),
                needed,
            );
            if written <= 0 {
                return String::from_utf8_lossy(bytes).into_owned();
            }
            return String::from_utf16_lossy(&buf[..written as usize]);
        }
    }
    #[cfg(not(windows))]
    String::from_utf8_lossy(bytes).into_owned()
}

/// 当前进程是否以管理员身份运行（非 Windows 恒为 true）
pub fn is_admin_user() -> bool {
    #[cfg(windows)]
    {
        #[link(name = "shell32")]
        extern "system" {
            fn IsUserAnAdmin() -> i32;
        }
        unsafe { IsUserAnAdmin() != 0 }
    }
    #[cfg(not(windows))]
    {
        true
    }
}

/// 通过 UAC 提权执行外部命令并等待结束（会弹出 Windows 管理员授权框）。
/// 用户取消授权时返回包含“已取消管理员权限授权”的错误。
#[cfg(windows)]
pub fn run_elevated(file: &str, args: &[String]) -> Result<(), String> {
    let safe_file = file.replace('\'', "''");
    let safe_args = args
        .iter()
        .map(|a| format!("'{}'", a.replace('\'', "''")))
        .collect::<Vec<_>>()
        .join(",");
    let ps = format!(
        "$ErrorActionPreference='Stop'; try {{ $p = Start-Process -Verb RunAs -WindowStyle Hidden -PassThru -Wait -FilePath '{safe_file}' -ArgumentList {safe_args}; exit $p.ExitCode }} catch {{ exit 1223 }}"
    );
    let out = sys_cmd("powershell")
        .args(["-NoProfile", "-NonInteractive", "-Command", &ps])
        .output()
        .map_err(|e| format!("请求管理员权限失败: {e}"))?;
    let code = out.status.code().unwrap_or(-1);
    if code == 0 {
        return Ok(());
    }
    if code == 1223 {
        return Err("已取消管理员权限授权，请重试；或右键以管理员身份运行 Xboard".into());
    }
    let detail = format!(
        "{} {}",
        decode_console_output(&out.stdout),
        decode_console_output(&out.stderr)
    );
    let detail = detail.trim();
    if detail.is_empty() {
        Err(format!("以管理员权限执行 {file} 失败（退出码 {code}）"))
    } else {
        Err(format!(
            "以管理员权限执行 {file} 失败（退出码 {code}）：{detail}"
        ))
    }
}
