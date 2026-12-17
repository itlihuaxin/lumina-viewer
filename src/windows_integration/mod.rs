use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::mpsc::Sender;

use crate::folder::SUPPORTED_EXTENSIONS;

pub fn reveal_in_explorer(path: &Path) -> Result<(), String> {
    #[cfg(windows)]
    {
        let arg = format!("/select,{}", path.display());
        Command::new("explorer.exe")
            .arg(arg)
            .spawn()
            .map_err(|e| format!("无法打开资源管理器: {e}"))?;
        Ok(())
    }
    #[cfg(not(windows))]
    {
        let _ = path;
        Err("当前仅支持 Windows 资源管理器".to_string())
    }
}

pub fn move_to_recycle_bin(path: &Path) -> Result<(), String> {
    trash::delete(path).map_err(|e| format!("移动到回收站失败: {e}"))
}

pub fn copy_image_to_clipboard(width: usize, height: usize, rgba: &[u8]) -> Result<(), String> {
    let mut clipboard = arboard::Clipboard::new().map_err(|e| format!("无法访问剪贴板: {e}"))?;
    let img = arboard::ImageData {
        width,
        height,
        bytes: std::borrow::Cow::Borrowed(rgba),
    };
    clipboard
        .set_image(img)
        .map_err(|e| format!("复制图片失败: {e}"))
}

pub fn copy_text_to_clipboard(text: &str) -> Result<(), String> {
    let mut clipboard = arboard::Clipboard::new().map_err(|e| format!("无法访问剪贴板: {e}"))?;
    clipboard
        .set_text(text.to_string())
        .map_err(|e| format!("复制文本失败: {e}"))
}

pub fn pick_image_file(initial_dir: Option<&Path>) -> Option<PathBuf> {
    let mut dialog = rfd::FileDialog::new()
        .set_title("打开图片")
        .add_filter("图片文件", SUPPORTED_EXTENSIONS);
    if let Some(dir) = initial_dir.filter(|d| d.is_dir()) {
        dialog = dialog.set_directory(dir);
    }
    dialog.pick_file()
}

pub fn pick_folder(initial_dir: Option<&Path>) -> Option<PathBuf> {
    let mut dialog = rfd::FileDialog::new().set_title("选择图片文件夹");
    if let Some(dir) = initial_dir.filter(|d| d.is_dir()) {
        dialog = dialog.set_directory(dir);
    }
    dialog.pick_folder()
}

pub fn open_windows_default_apps() -> Result<(), String> {
    #[cfg(windows)]
    {
        Command::new("cmd")
            .args(["/C", "start", "", "ms-settings:defaultapps"])
            .spawn()
            .map_err(|e| format!("无法打开默认应用设置: {e}"))?;
        Ok(())
    }
    #[cfg(not(windows))]
    {
        Err("仅支持 Windows".to_string())
    }
}

pub fn set_as_desktop_wallpaper(path: &Path) -> Result<(), String> {
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        use windows::Win32::UI::WindowsAndMessaging::{
            SPI_SETDESKWALLPAPER, SPIF_SENDCHANGE, SPIF_UPDATEINIFILE, SystemParametersInfoW,
        };

        let ext = path
            .extension()
            .and_then(|e| e.to_str())
            .map(|s| s.to_ascii_lowercase())
            .unwrap_or_default();

        // Windows desktop wallpaper API natively handles BMP/JPG/PNG reliably; convert others to PNG cache.
        let wallpaper_path = if matches!(ext.as_str(), "jpg" | "jpeg" | "png" | "bmp") {
            path.to_path_buf()
        } else {
            let cache_dir = dirs::data_local_dir()
                .unwrap_or_else(std::env::temp_dir)
                .join("LuminaViewer");
            let _ = std::fs::create_dir_all(&cache_dir);
            let target = cache_dir.join("wallpaper.png");
            let dyn_img = image::open(path).map_err(|e| format!("转换壁纸失败: {e}"))?;
            dyn_img
                .save(&target)
                .map_err(|e| format!("保存壁纸缓存失败: {e}"))?;
            target
        };

        let wide: Vec<u16> = wallpaper_path
            .as_os_str()
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();

        unsafe {
            SystemParametersInfoW(
                SPI_SETDESKWALLPAPER,
                0,
                Some(wide.as_ptr() as *mut _),
                SPIF_UPDATEINIFILE | SPIF_SENDCHANGE,
            )
            .map_err(|e| format!("设置桌面壁纸失败: {e}"))?;
        }
        Ok(())
    }
    #[cfg(not(windows))]
    {
        let _ = path;
        Err("仅支持 Windows".to_string())
    }
}

#[cfg(windows)]
mod single_instance {
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;
    use std::path::{Path, PathBuf};
    use std::sync::mpsc::Sender;
    use std::thread;

    use windows::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
    use windows::Win32::Storage::FileSystem::{
        CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_GENERIC_WRITE, FILE_SHARE_NONE, FlushFileBuffers,
        OPEN_EXISTING, PIPE_ACCESS_INBOUND, ReadFile, WriteFile,
    };
    use windows::Win32::System::Pipes::{
        ConnectNamedPipe, CreateNamedPipeW, DisconnectNamedPipe, PIPE_READMODE_BYTE,
        PIPE_TYPE_BYTE, PIPE_UNLIMITED_INSTANCES, PIPE_WAIT, WaitNamedPipeW,
    };
    use windows::core::PCWSTR;

    const PIPE_NAME: &str = r"\\.\pipe\LuminaImageViewerSingleInstanceV1";

    fn to_wide(s: &str) -> Vec<u16> {
        OsStr::new(s)
            .encode_wide()
            .chain(std::iter::once(0))
            .collect()
    }

    pub fn try_forward_to_existing(path: Option<&Path>) -> bool {
        let wide = to_wide(PIPE_NAME);
        unsafe {
            // Fast check if an instance pipe is listening
            let _ = WaitNamedPipeW(PCWSTR(wide.as_ptr()), 120);
            let Ok(handle) = CreateFileW(
                PCWSTR(wide.as_ptr()),
                FILE_GENERIC_WRITE.0,
                FILE_SHARE_NONE,
                None,
                OPEN_EXISTING,
                FILE_ATTRIBUTE_NORMAL,
                None,
            ) else {
                return false;
            };
            if handle == INVALID_HANDLE_VALUE {
                return false;
            }
            let payload = match path {
                Some(p) => p.to_string_lossy().into_owned(),
                None => String::from("__FOCUS__"),
            };
            let bytes = payload.as_bytes();
            let mut written = 0u32;
            let ok = WriteFile(handle, Some(bytes), Some(&mut written), None).is_ok();
            let _ = FlushFileBuffers(handle);
            let _ = CloseHandle(handle);
            ok
        }
    }

    pub fn spawn_ipc_listener(tx: Sender<Option<PathBuf>>) {
        thread::Builder::new()
            .name("lumina-ipc-server".into())
            .spawn(move || {
                let wide = to_wide(PIPE_NAME);
                loop {
                    unsafe {
                        let pipe = CreateNamedPipeW(
                            PCWSTR(wide.as_ptr()),
                            PIPE_ACCESS_INBOUND,
                            PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT,
                            PIPE_UNLIMITED_INSTANCES,
                            4096,
                            4096,
                            0,
                            None,
                        );
                        if pipe == INVALID_HANDLE_VALUE {
                            thread::sleep(std::time::Duration::from_millis(500));
                            continue;
                        }

                        let connected = ConnectNamedPipe(pipe, None).is_ok()
                            || windows::Win32::Foundation::GetLastError()
                                == windows::Win32::Foundation::ERROR_PIPE_CONNECTED;
                        if connected {
                            let mut buf = vec![0u8; 8192];
                            let mut read = 0u32;
                            if ReadFile(pipe, Some(&mut buf), Some(&mut read), None).is_ok()
                                && read > 0
                            {
                                let msg = String::from_utf8_lossy(&buf[..read as usize])
                                    .trim()
                                    .to_string();
                                let incoming = if msg.is_empty() || msg == "__FOCUS__" {
                                    None
                                } else {
                                    Some(PathBuf::from(msg))
                                };
                                if tx.send(incoming).is_err() {
                                    let _ = DisconnectNamedPipe(pipe);
                                    let _ = CloseHandle(pipe);
                                    break;
                                }
                            }
                            let _ = DisconnectNamedPipe(pipe);
                        }
                        let _ = CloseHandle(pipe);
                    }
                }
            })
            .ok();
    }
}

pub fn try_forward_to_existing_instance(path: Option<&Path>) -> bool {
    #[cfg(windows)]
    {
        single_instance::try_forward_to_existing(path)
    }
    #[cfg(not(windows))]
    {
        let _ = path;
        false
    }
}

pub fn spawn_ipc_listener(tx: Sender<Option<PathBuf>>) {
    #[cfg(windows)]
    {
        single_instance::spawn_ipc_listener(tx);
    }
    #[cfg(not(windows))]
    {
        let _ = tx;
    }
}
