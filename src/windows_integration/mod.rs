pub mod tray;

use std::collections::VecDeque;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll, Waker};

use crate::folder::SUPPORTED_EXTENSIONS;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IpcCommand {
    Open(PathBuf),
    Show,
    Quit,
}

struct ChannelInner<T> {
    queue: VecDeque<T>,
    waker: Option<Waker>,
    on_send: Option<Arc<dyn Fn() + Send + Sync>>,
    closed: bool,
}

/// Zero-dependency event-driven async channel (<0.1ms wakeup, replaces polling timers).
/// Supports both Rust `Future` wakers and direct UI repaint callbacks (e.g. `egui::Context::request_repaint`).
pub struct AsyncSender<T> {
    inner: Arc<Mutex<ChannelInner<T>>>,
}

impl<T> Clone for AsyncSender<T> {
    fn clone(&self) -> Self {
        Self {
            inner: self.inner.clone(),
        }
    }
}

impl<T> AsyncSender<T> {
    pub fn send(&self, value: T) -> bool {
        let (waker, on_send) = {
            let mut g = self.inner.lock().unwrap();
            if g.closed {
                return false;
            }
            g.queue.push_back(value);
            (g.waker.take(), g.on_send.clone())
        };
        if let Some(w) = waker {
            w.wake();
        }
        if let Some(cb) = on_send {
            cb();
        }
        true
    }
}

pub struct AsyncReceiver<T> {
    inner: Arc<Mutex<ChannelInner<T>>>,
}

impl<T> AsyncReceiver<T> {
    #[allow(dead_code)]
    pub fn recv(&self) -> RecvFuture<'_, T> {
        RecvFuture { inner: &self.inner }
    }

    pub fn try_recv(&self) -> Option<T> {
        self.inner.lock().unwrap().queue.pop_front()
    }

    /// Registers a notification callback invoked whenever a new message arrives.
    /// If messages are already queued, fires immediately so no early signal is lost.
    pub fn set_on_send(&self, cb: Arc<dyn Fn() + Send + Sync>) {
        let has_pending = {
            let mut g = self.inner.lock().unwrap();
            g.on_send = Some(cb.clone());
            !g.queue.is_empty()
        };
        if has_pending {
            cb();
        }
    }
}

impl<T> Drop for AsyncReceiver<T> {
    fn drop(&mut self) {
        let mut g = self.inner.lock().unwrap();
        g.closed = true;
    }
}

#[allow(dead_code)]
pub struct RecvFuture<'a, T> {
    inner: &'a Arc<Mutex<ChannelInner<T>>>,
}

impl<T> Future for RecvFuture<'_, T> {
    type Output = Option<T>;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let mut g = self.inner.lock().unwrap();
        if let Some(v) = g.queue.pop_front() {
            return Poll::Ready(Some(v));
        }
        if g.closed {
            return Poll::Ready(None);
        }
        g.waker = Some(cx.waker().clone());
        Poll::Pending
    }
}

pub fn async_channel<T>() -> (AsyncSender<T>, AsyncReceiver<T>) {
    let inner = Arc::new(Mutex::new(ChannelInner {
        queue: VecDeque::new(),
        waker: None,
        on_send: None,
        closed: false,
    }));
    (
        AsyncSender {
            inner: inner.clone(),
        },
        AsyncReceiver { inner },
    )
}

pub fn extract_win32_hwnd<W: raw_window_handle::HasWindowHandle>(window: &W) -> Option<isize> {
    #[cfg(windows)]
    {
        use raw_window_handle::RawWindowHandle;
        match window.window_handle().ok()?.as_raw() {
            RawWindowHandle::Win32(handle) => Some(handle.hwnd.get()),
            _ => None,
        }
    }
    #[cfg(not(windows))]
    {
        let _ = window;
        None
    }
}

pub fn apply_win11_window_style(hwnd_raw: isize, dark: bool) {
    #[cfg(windows)]
    {
        use windows::Win32::Foundation::HWND;
        use windows::Win32::Graphics::Dwm::{
            DWMWA_USE_IMMERSIVE_DARK_MODE, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND,
            DwmSetWindowAttribute,
        };
        if hwnd_raw != 0 {
            let hwnd = HWND(hwnd_raw as *mut _);
            let corner = DWMWCP_ROUND.0 as u32;
            let dark_val: u32 = if dark { 1 } else { 0 };
            unsafe {
                let _ = DwmSetWindowAttribute(
                    hwnd,
                    DWMWA_WINDOW_CORNER_PREFERENCE,
                    (&raw const corner).cast(),
                    std::mem::size_of::<u32>() as u32,
                );
                let _ = DwmSetWindowAttribute(
                    hwnd,
                    DWMWA_USE_IMMERSIVE_DARK_MODE,
                    (&raw const dark_val).cast(),
                    std::mem::size_of::<u32>() as u32,
                );
            }
        }
    }
    #[cfg(not(windows))]
    {
        let _ = (hwnd_raw, dark);
    }
}

pub fn activate_window_hwnd(hwnd_raw: isize) {
    #[cfg(windows)]
    {
        use windows::Win32::Foundation::HWND;
        use windows::Win32::UI::Input::KeyboardAndMouse::{
            INPUT, INPUT_0, INPUT_KEYBOARD, KEYBD_EVENT_FLAGS, KEYBDINPUT, KEYEVENTF_KEYUP,
            SendInput, SetActiveWindow, SetFocus, VK_MENU,
        };
        use windows::Win32::UI::WindowsAndMessaging::{
            IsIconic, SW_RESTORE, SetForegroundWindow, ShowWindow,
        };
        if hwnd_raw != 0 {
            unsafe {
                let hwnd = HWND(hwnd_raw as *mut _);
                if IsIconic(hwnd).as_bool() {
                    let _ = ShowWindow(hwnd, SW_RESTORE);
                }
                let _ = SetActiveWindow(hwnd);
                let _ = SetFocus(Some(hwnd));
                let inputs = [
                    INPUT {
                        r#type: INPUT_KEYBOARD,
                        Anonymous: INPUT_0 {
                            ki: KEYBDINPUT {
                                wVk: VK_MENU,
                                dwFlags: KEYBD_EVENT_FLAGS(0),
                                ..Default::default()
                            },
                        },
                    },
                    INPUT {
                        r#type: INPUT_KEYBOARD,
                        Anonymous: INPUT_0 {
                            ki: KEYBDINPUT {
                                wVk: VK_MENU,
                                dwFlags: KEYEVENTF_KEYUP,
                                ..Default::default()
                            },
                        },
                    },
                ];
                let _ = SendInput(&inputs, std::mem::size_of::<INPUT>() as i32);
                let _ = SetForegroundWindow(hwnd);
            }
        }
    }
    #[cfg(not(windows))]
    {
        let _ = hwnd_raw;
    }
}

pub fn is_iconic_hwnd(hwnd_raw: isize) -> bool {
    #[cfg(windows)]
    {
        use windows::Win32::Foundation::HWND;
        use windows::Win32::UI::WindowsAndMessaging::IsIconic;
        if hwnd_raw != 0 {
            unsafe { IsIconic(HWND(hwnd_raw as *mut _)).as_bool() }
        } else {
            false
        }
    }
    #[cfg(not(windows))]
    {
        let _ = hwnd_raw;
        false
    }
}

pub fn set_window_cloaked(hwnd_raw: isize, cloaked: bool) {
    #[cfg(windows)]
    {
        use windows::Win32::Foundation::HWND;
        use windows::Win32::Graphics::Dwm::{DWMWA_CLOAK, DwmSetWindowAttribute};
        if hwnd_raw != 0 {
            let value: u32 = if cloaked { 1 } else { 0 };
            unsafe {
                let _ = DwmSetWindowAttribute(
                    HWND(hwnd_raw as *mut _),
                    DWMWA_CLOAK,
                    (&raw const value).cast(),
                    std::mem::size_of::<u32>() as u32,
                );
            }
        }
    }
    #[cfg(not(windows))]
    {
        let _ = (hwnd_raw, cloaked);
    }
}

pub fn is_window_visible_hwnd(hwnd_raw: isize) -> bool {
    #[cfg(windows)]
    {
        use windows::Win32::Foundation::HWND;
        use windows::Win32::UI::WindowsAndMessaging::IsWindowVisible;
        if hwnd_raw != 0 {
            unsafe { IsWindowVisible(HWND(hwnd_raw as *mut _)).as_bool() }
        } else {
            false
        }
    }
    #[cfg(not(windows))]
    {
        let _ = hwnd_raw;
        true
    }
}

/// Thread-safe wakeup called from the IPC/tray thread when a new command arrives while the window
/// is hidden in tray standby. Cloaks via DWM first so zero pixels are composited, then posts
/// `ShowWindowAsync(SW_SHOWNA)` to flip `WS_VISIBLE=true` immediately, bypassing eframe's 100ms
/// `INVISIBLE_WINDOW_REPAINT_INTERVAL` throttle completely.
pub fn wake_hidden_window_cloaked_async(hwnd_raw: isize) {
    #[cfg(windows)]
    {
        use windows::Win32::Foundation::HWND;
        use windows::Win32::Graphics::Gdi::InvalidateRect;
        use windows::Win32::UI::WindowsAndMessaging::{
            IsWindowVisible, SW_SHOWNA, ShowWindowAsync,
        };
        if hwnd_raw != 0 {
            unsafe {
                let hwnd = HWND(hwnd_raw as *mut _);
                if !IsWindowVisible(hwnd).as_bool() {
                    set_window_cloaked(hwnd_raw, true);
                    let _ = ShowWindowAsync(hwnd, SW_SHOWNA);
                    let _ = InvalidateRect(Some(hwnd), None, false);
                }
            }
        }
    }
    #[cfg(not(windows))]
    {
        let _ = hwnd_raw;
    }
}

/// Asks Windows to trim unused working-set pages when entering background tray standby.
/// Pages stay warm in the OS standby page list (zero disk I/O on wake) while dropping
/// idle Private Working Set dramatically.
pub fn trim_process_working_set() {
    #[cfg(windows)]
    {
        use windows::Win32::System::Memory::{
            SETPROCESSWORKINGSETSIZEEX_FLAGS, SetProcessWorkingSetSizeEx,
        };
        use windows::Win32::System::Threading::GetCurrentProcess;
        unsafe {
            let _ = SetProcessWorkingSetSizeEx(
                GetCurrentProcess(),
                usize::MAX,
                usize::MAX,
                SETPROCESSWORKINGSETSIZEEX_FLAGS(0),
            );
        }
    }
}

pub fn show_window_hwnd_no_activate(hwnd_raw: isize) {
    #[cfg(windows)]
    {
        use windows::Win32::Foundation::HWND;
        use windows::Win32::UI::WindowsAndMessaging::{
            IsIconic, SW_RESTORE, SW_SHOWNA, ShowWindow,
        };
        if hwnd_raw != 0 {
            unsafe {
                let hwnd = HWND(hwnd_raw as *mut _);
                if IsIconic(hwnd).as_bool() {
                    let _ = ShowWindow(hwnd, SW_RESTORE);
                } else {
                    let _ = ShowWindow(hwnd, SW_SHOWNA);
                }
            }
        }
    }
    #[cfg(not(windows))]
    {
        let _ = hwnd_raw;
    }
}

#[allow(dead_code)]
pub fn force_redraw_window_now(hwnd_raw: isize) {
    #[cfg(windows)]
    {
        use windows::Win32::Foundation::HWND;
        use windows::Win32::Graphics::Gdi::{RDW_INVALIDATE, RDW_UPDATENOW, RedrawWindow};
        if hwnd_raw != 0 {
            unsafe {
                let _ = RedrawWindow(
                    Some(HWND(hwnd_raw as *mut _)),
                    None,
                    None,
                    RDW_INVALIDATE | RDW_UPDATENOW,
                );
            }
        }
    }
    #[cfg(not(windows))]
    {
        let _ = hwnd_raw;
    }
}

pub fn dwm_flush() {
    #[cfg(windows)]
    {
        use windows::Win32::Graphics::Dwm::DwmFlush;
        unsafe {
            let _ = DwmFlush();
        }
    }
}

pub fn hide_window_hwnd(hwnd_raw: isize) {
    #[cfg(windows)]
    {
        use windows::Win32::Foundation::HWND;
        use windows::Win32::UI::WindowsAndMessaging::{SW_HIDE, ShowWindow};
        if hwnd_raw != 0 {
            unsafe {
                let _ = ShowWindow(HWND(hwnd_raw as *mut _), SW_HIDE);
            }
        }
    }
    #[cfg(not(windows))]
    {
        let _ = hwnd_raw;
    }
}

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

#[cfg(windows)]
fn extract_exe_from_command(cmd: &str) -> Option<String> {
    let trimmed = cmd.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Some(rest) = trimmed.strip_prefix('"') {
        rest.split('"')
            .next()
            .filter(|s| !s.is_empty())
            .map(str::to_string)
    } else {
        trimmed
            .split_whitespace()
            .next()
            .filter(|s| !s.is_empty())
            .map(str::to_string)
    }
}

#[cfg(windows)]
fn normalize_win_path_key(raw: &str) -> String {
    let stripped = crate::folder::strip_verbatim_prefix(Path::new(raw));
    stripped
        .to_string_lossy()
        .replace('/', "\\")
        .trim()
        .trim_end_matches('\\')
        .to_ascii_lowercase()
}

#[cfg(windows)]
fn same_win_path(a: &str, b: &str) -> bool {
    let na = normalize_win_path_key(a);
    let nb = normalize_win_path_key(b);
    !na.is_empty() && na == nb
}

#[cfg(windows)]
#[derive(Debug, Default, Clone)]
struct RecordedInstallState {
    exe_path: Option<String>,
    exe_name: Option<String>,
    /// `Some(true)` = Lumina explicitly recorded owning `Applications\<exe_name>`.
    /// `Some(false)` = Lumina detected a third-party conflict and skipped `Applications\<exe_name>`.
    /// `None` = legacy install before `InstallState` existed (must verify command + owner carefully).
    owned_applications_key: Option<bool>,
}

#[cfg(windows)]
fn read_recorded_install_state(root: &winreg::RegKey) -> RecordedInstallState {
    use winreg::enums::KEY_READ;

    const PROG_ID: &str = "LuminaViewer.Image";
    const INSTALL_STATE_PATH: &str = r"Software\LuminaViewer\InstallState";

    let mut state = RecordedInstallState::default();
    if let Ok(key) = root.open_subkey_with_flags(INSTALL_STATE_PATH, KEY_READ) {
        if let Ok(p) = key.get_value::<String, _>("InstalledExePath") {
            if !p.trim().is_empty() {
                state.exe_path = Some(p);
            }
        }
        if let Ok(n) = key.get_value::<String, _>("InstalledExeName") {
            if !n.trim().is_empty() {
                state.exe_name = Some(n);
            }
        }
        if let Ok(v) = key.get_value::<String, _>("OwnedApplicationsKey") {
            state.owned_applications_key = Some(v == "1");
        }
    }

    // Legacy fallback: discover prior path only from Lumina's own ProgID open command
    if state.exe_path.is_none() {
        if let Ok(cmd_key) = root.open_subkey_with_flags(
            format!(r"Software\Classes\{PROG_ID}\shell\open\command"),
            KEY_READ,
        ) {
            if let Ok(cmd) = cmd_key.get_value::<String, _>("") {
                state.exe_path = extract_exe_from_command(&cmd);
            }
        }
    }
    if state.exe_name.is_none() {
        state.exe_name = state.exe_path.as_deref().and_then(|p| {
            Path::new(p)
                .file_name()
                .and_then(|n| n.to_str())
                .map(str::to_string)
        });
    }
    state
}

#[cfg(windows)]
fn delete_key_if_empty(root: &winreg::RegKey, sub_path: &str) {
    use winreg::enums::KEY_READ;

    let is_empty = match root.open_subkey_with_flags(sub_path, KEY_READ) {
        Ok(k) => k.enum_values().next().is_none() && k.enum_keys().next().is_none(),
        Err(_) => false,
    };
    if is_empty {
        let _ = root.delete_subkey(sub_path);
    }
}

#[cfg(windows)]
fn delete_mui_cache_for_exe(root: &winreg::RegKey, exe_str: &str) {
    use winreg::enums::KEY_SET_VALUE;
    if let Ok(mui) = root.open_subkey_with_flags(
        r"Software\Classes\Local Settings\Software\Microsoft\Windows\Shell\MuiCache",
        KEY_SET_VALUE,
    ) {
        let _ = mui.delete_value(format!("{exe_str}.FriendlyAppName"));
        let _ = mui.delete_value(format!("{exe_str}.ApplicationCompany"));
    }
}

/// Checks whether Lumina is allowed to write/update `Software\Classes\Applications\<exe_name>`
/// without clobbering another application that happens to share the same executable basename.
#[cfg(windows)]
fn can_claim_applications_key(
    root: &winreg::RegKey,
    exe_name: &str,
    new_exe_path: &str,
    prev: &RecordedInstallState,
) -> bool {
    use winreg::enums::KEY_READ;

    let app_path = format!(r"Software\Classes\Applications\{exe_name}");
    let Ok(app_key) = root.open_subkey_with_flags(&app_path, KEY_READ) else {
        // Key does not exist yet -> safe to create and claim.
        return true;
    };

    // Completely empty key (no values and no subkeys) -> safe to claim.
    if app_key.enum_values().next().is_none() && app_key.enum_keys().next().is_none() {
        return true;
    }

    let owner_is_lumina = app_key
        .get_value::<String, _>("LuminaOwner")
        .is_ok_and(|v| v == "LuminaViewer");

    let existing_cmd_exe = root
        .open_subkey_with_flags(format!(r"{app_path}\shell\open\command"), KEY_READ)
        .ok()
        .and_then(|k| k.get_value::<String, _>("").ok())
        .and_then(|cmd| extract_exe_from_command(&cmd));

    if let Some(cmd_exe) = existing_cmd_exe.as_deref() {
        // Already pointing to our exact target executable -> safe idempotent update.
        if same_win_path(cmd_exe, new_exe_path) {
            return true;
        }
        // Migrating our own previously owned installation to a new path.
        if let Some(prev_exe) = prev.exe_path.as_deref() {
            let prev_owned = prev.owned_applications_key.unwrap_or(owner_is_lumina);
            if prev_owned && same_win_path(cmd_exe, prev_exe) {
                return true;
            }
        }
        // Points to some other program -> conflict! Preserve third-party key untouched.
        return false;
    }

    // No open command exists; only claim if explicitly tagged as owned by Lumina.
    owner_is_lumina
}

/// Surgically removes ONLY Lumina-written values and now-empty subkeys under
/// `Software\Classes\Applications\<exe_name>` AFTER confirming the current open command still
/// points to `expected_exe_path`. Any third-party command, extra values, or extra subkeys
/// (such as `shell\edit`) are strictly preserved.
#[cfg(windows)]
fn cleanup_owned_applications_key(root: &winreg::RegKey, exe_name: &str, expected_exe_path: &str) {
    use winreg::enums::{KEY_READ, KEY_SET_VALUE};

    const APP_NAME: &str = "Lumina Image Viewer";
    let app_path = format!(r"Software\Classes\Applications\{exe_name}");
    let cmd_path = format!(r"{app_path}\shell\open\command");

    // Verify CURRENT open command still belongs to our recorded executable path.
    let current_cmd_exe = root
        .open_subkey_with_flags(&cmd_path, KEY_READ)
        .ok()
        .and_then(|k| k.get_value::<String, _>("").ok())
        .and_then(|cmd| extract_exe_from_command(&cmd));
    let Some(cmd_exe) = current_cmd_exe else {
        return;
    };
    if !same_win_path(&cmd_exe, expected_exe_path) {
        // Another application has taken over this Applications key -> do not touch it!
        return;
    }

    let expected_icon = format!("\"{expected_exe_path}\",0");

    // 1. Remove Lumina-owned values from Applications\<exe_name>
    if let Ok(k) = root.open_subkey_with_flags(&app_path, KEY_READ | KEY_SET_VALUE) {
        let _ = k.delete_value("LuminaOwner");
        if k.get_value::<String, _>("FriendlyAppName")
            .is_ok_and(|v| v == APP_NAME)
        {
            let _ = k.delete_value("FriendlyAppName");
        }
    }

    // 2. Remove matching DefaultIcon default value
    let icon_path = format!(r"{app_path}\DefaultIcon");
    if let Ok(k) = root.open_subkey_with_flags(&icon_path, KEY_READ | KEY_SET_VALUE) {
        if k.get_value::<String, _>("")
            .is_ok_and(|v| v.eq_ignore_ascii_case(&expected_icon))
        {
            let _ = k.delete_value("");
        }
    }

    // 3. Remove matching shell\open\command default value & shell\open FriendlyAppName
    if let Ok(k) = root.open_subkey_with_flags(&cmd_path, KEY_SET_VALUE) {
        let _ = k.delete_value("");
    }
    let open_path = format!(r"{app_path}\shell\open");
    if let Ok(k) = root.open_subkey_with_flags(&open_path, KEY_READ | KEY_SET_VALUE) {
        if k.get_value::<String, _>("FriendlyAppName")
            .is_ok_and(|v| v == APP_NAME)
        {
            let _ = k.delete_value("FriendlyAppName");
        }
    }

    // 4. Remove ONLY Lumina's registered extension entries in SupportedTypes
    let sup_path = format!(r"{app_path}\SupportedTypes");
    if let Ok(k) = root.open_subkey_with_flags(&sup_path, KEY_SET_VALUE) {
        for ext in SUPPORTED_EXTENSIONS {
            let _ = k.delete_value(format!(".{ext}"));
        }
    }

    // 5. Prune ONLY empty subkeys bottom-up (never recursive delete!)
    delete_key_if_empty(root, &sup_path);
    delete_key_if_empty(root, &icon_path);
    delete_key_if_empty(root, &cmd_path);
    delete_key_if_empty(root, &open_path);
    delete_key_if_empty(root, &format!(r"{app_path}\shell"));
    delete_key_if_empty(root, &app_path);
}

#[cfg(windows)]
fn register_file_associations_under(root: &winreg::RegKey, exe_path: &Path) -> Result<(), String> {
    use winreg::enums::REG_NONE;

    let exe_str = crate::folder::strip_verbatim_prefix(exe_path)
        .to_string_lossy()
        .into_owned();
    let exe_name = exe_path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("lumina-viewer.exe")
        .to_string();

    const APP_NAME: &str = "Lumina Image Viewer";
    const PROG_ID: &str = "LuminaViewer.Image";
    const CAP_PATH: &str = r"Software\LuminaViewer\Capabilities";
    const INSTALL_STATE_PATH: &str = r"Software\LuminaViewer\InstallState";

    let prev = read_recorded_install_state(root);

    // Path migration hygiene: if Lumina was previously installed at a different path,
    // remove our old MuiCache entries (and our old owned Applications\<old_name> if renamed).
    if let Some(prev_exe) = prev.exe_path.as_deref() {
        if !same_win_path(prev_exe, &exe_str) {
            delete_mui_cache_for_exe(root, prev_exe);
            if let Some(prev_name) = prev.exe_name.as_deref() {
                if !prev_name.eq_ignore_ascii_case(&exe_name)
                    && prev.owned_applications_key != Some(false)
                {
                    cleanup_owned_applications_key(root, prev_name, prev_exe);
                }
            }
        }
    }

    let icon_val = format!("\"{exe_str}\",0");
    let open_cmd = format!("\"{exe_str}\" \"%1\"");

    // 1. ProgID (with Application subkey + DefaultIcon + shell\open\command)
    let (prog_key, _) = root
        .create_subkey(format!(r"Software\Classes\{PROG_ID}"))
        .map_err(|e| format!("写入 ProgID 失败: {e}"))?;
    prog_key
        .set_value("", &APP_NAME)
        .map_err(|e| format!("写入 ProgID 名称失败: {e}"))?;
    prog_key
        .set_value("FriendlyTypeName", &"Lumina Image")
        .map_err(|e| format!("写入 FriendlyTypeName 失败: {e}"))?;

    let (prog_app, _) = prog_key
        .create_subkey("Application")
        .map_err(|e| format!("写入 ProgID Application 失败: {e}"))?;
    prog_app
        .set_value("ApplicationName", &APP_NAME)
        .map_err(|e| format!("写入 ApplicationName 失败: {e}"))?;
    prog_app
        .set_value("ApplicationIcon", &icon_val)
        .map_err(|e| format!("写入 ApplicationIcon 失败: {e}"))?;
    prog_app
        .set_value(
            "ApplicationDescription",
            &"Fast GPU-accelerated image viewer",
        )
        .map_err(|e| format!("写入 ApplicationDescription 失败: {e}"))?;

    let (prog_icon, _) = prog_key
        .create_subkey("DefaultIcon")
        .map_err(|e| format!("写入 DefaultIcon 失败: {e}"))?;
    prog_icon
        .set_value("", &icon_val)
        .map_err(|e| format!("写入 DefaultIcon 值失败: {e}"))?;

    let (prog_open, _) = prog_key
        .create_subkey(r"shell\open")
        .map_err(|e| format!("写入 shell\\open 失败: {e}"))?;
    prog_open
        .set_value("FriendlyAppName", &APP_NAME)
        .map_err(|e| format!("写入 FriendlyAppName 失败: {e}"))?;

    let (prog_cmd, _) = prog_key
        .create_subkey(r"shell\open\command")
        .map_err(|e| format!("写入打开命令失败: {e}"))?;
    prog_cmd
        .set_value("", &open_cmd)
        .map_err(|e| format!("写入打开命令值失败: {e}"))?;

    // 2. Applications\<exe> ONLY if unclaimed or already owned by Lumina (prevents clobbering
    //    third-party apps when a portable binary is renamed to a colliding basename).
    let claim_app_key = can_claim_applications_key(root, &exe_name, &exe_str, &prev);
    let supported_types = if claim_app_key {
        let (app_key, _) = root
            .create_subkey(format!(r"Software\Classes\Applications\{exe_name}"))
            .map_err(|e| format!("写入 Applications 失败: {e}"))?;
        app_key
            .set_value("LuminaOwner", &"LuminaViewer")
            .map_err(|e| format!("写入 Applications 归属标记失败: {e}"))?;
        app_key
            .set_value("FriendlyAppName", &APP_NAME)
            .map_err(|e| format!("写入 Applications FriendlyAppName 失败: {e}"))?;
        let (k, _) = app_key
            .create_subkey("DefaultIcon")
            .map_err(|e| format!("写入 Applications DefaultIcon 失败: {e}"))?;
        k.set_value("", &icon_val)
            .map_err(|e| format!("写入 Applications DefaultIcon 值失败: {e}"))?;
        let (k, _) = app_key
            .create_subkey(r"shell\open")
            .map_err(|e| format!("写入 Applications shell\\open 失败: {e}"))?;
        k.set_value("FriendlyAppName", &APP_NAME)
            .map_err(|e| format!("写入 Applications shell\\open 值失败: {e}"))?;
        let (k, _) = app_key
            .create_subkey(r"shell\open\command")
            .map_err(|e| format!("写入 Applications shell\\open\\command 失败: {e}"))?;
        k.set_value("", &open_cmd)
            .map_err(|e| format!("写入 Applications 打开命令值失败: {e}"))?;
        let (st, _) = app_key
            .create_subkey("SupportedTypes")
            .map_err(|e| format!("写入 SupportedTypes 失败: {e}"))?;
        Some(st)
    } else {
        None
    };

    // 3. Capabilities, InstallState & RegisteredApplications (create_subkey uses RegCreateKeyExW)
    let (cap_key, _) = root
        .create_subkey(CAP_PATH)
        .map_err(|e| format!("写入 Capabilities 失败: {e}"))?;
    cap_key
        .set_value("ApplicationName", &APP_NAME)
        .map_err(|e| format!("写入 Capabilities ApplicationName 失败: {e}"))?;
    cap_key
        .set_value(
            "ApplicationDescription",
            &"Fast GPU-accelerated image viewer",
        )
        .map_err(|e| format!("写入 Capabilities ApplicationDescription 失败: {e}"))?;
    cap_key
        .set_value("ApplicationIcon", &icon_val)
        .map_err(|e| format!("写入 Capabilities ApplicationIcon 失败: {e}"))?;
    let (assoc_key, _) = cap_key
        .create_subkey("FileAssociations")
        .map_err(|e| format!("写入 FileAssociations 失败: {e}"))?;

    let (install_state, _) = root
        .create_subkey(INSTALL_STATE_PATH)
        .map_err(|e| format!("写入 InstallState 失败: {e}"))?;
    install_state
        .set_value("InstalledExePath", &exe_str)
        .map_err(|e| format!("写入 InstalledExePath 失败: {e}"))?;
    install_state
        .set_value("InstalledExeName", &exe_name)
        .map_err(|e| format!("写入 InstalledExeName 失败: {e}"))?;
    install_state
        .set_value(
            "OwnedApplicationsKey",
            &(if claim_app_key { "1" } else { "0" }),
        )
        .map_err(|e| format!("写入 OwnedApplicationsKey 失败: {e}"))?;

    let (reg_apps, _) = root
        .create_subkey(r"Software\RegisteredApplications")
        .map_err(|e| format!("写入 RegisteredApplications 失败: {e}"))?;
    reg_apps
        .set_value("LuminaViewer", &CAP_PATH)
        .map_err(|e| format!("写入 RegisteredApplications 值失败: {e}"))?;

    // 4. MuiCache friendly display name for Explorer "Open with" menu (shared key, never recreates)
    let (mui_key, _) = root
        .create_subkey(r"Software\Classes\Local Settings\Software\Microsoft\Windows\Shell\MuiCache")
        .map_err(|e| format!("写入 MuiCache 失败: {e}"))?;
    mui_key
        .set_value(format!("{exe_str}.FriendlyAppName"), &APP_NAME)
        .map_err(|e| format!("写入 MuiCache FriendlyAppName 失败: {e}"))?;
    mui_key
        .set_value(format!("{exe_str}.ApplicationCompany"), &"Lumina")
        .map_err(|e| format!("写入 MuiCache ApplicationCompany 失败: {e}"))?;

    // 5. Register all extensions in Capabilities, owned SupportedTypes, Classes\OpenWithProgids,
    //    and Explorer\FileExts\<ext>\OpenWithProgids (required by Windows 11 Open With menu)
    let empty_none = winreg::RegValue {
        vtype: REG_NONE,
        bytes: std::borrow::Cow::Borrowed(&[]),
    };
    for ext in SUPPORTED_EXTENSIONS {
        let dot_ext = format!(".{ext}");
        assoc_key
            .set_value(&dot_ext, &PROG_ID)
            .map_err(|e| format!("写入 FileAssociations {dot_ext} 失败: {e}"))?;
        if let Some(ref st) = supported_types {
            st.set_value(&dot_ext, &"")
                .map_err(|e| format!("写入 SupportedTypes {dot_ext} 失败: {e}"))?;
        }

        let (ow_classes, _) = root
            .create_subkey(format!(r"Software\Classes\{dot_ext}\OpenWithProgids"))
            .map_err(|e| format!("写入 Classes\\{dot_ext}\\OpenWithProgids 失败: {e}"))?;
        ow_classes
            .set_raw_value(PROG_ID, &empty_none)
            .map_err(|e| format!("写入 Classes\\{dot_ext} ProgId 失败: {e}"))?;

        let (ow_explorer, _) = root
            .create_subkey(format!(
                r"Software\Microsoft\Windows\CurrentVersion\Explorer\FileExts\{dot_ext}\OpenWithProgids"
            ))
            .map_err(|e| format!("写入 Explorer\\{dot_ext}\\OpenWithProgids 失败: {e}"))?;
        ow_explorer
            .set_raw_value(PROG_ID, &empty_none)
            .map_err(|e| format!("写入 Explorer\\{dot_ext} ProgId 失败: {e}"))?;
    }

    Ok(())
}

#[cfg(windows)]
#[allow(dead_code)]
fn unregister_file_associations_under(
    root: &winreg::RegKey,
    exe_path: Option<&Path>,
) -> Result<(), String> {
    use winreg::enums::KEY_SET_VALUE;

    const PROG_ID: &str = "LuminaViewer.Image";

    // Discover ownership strictly from Lumina's own InstallState / ProgID record.
    // Never blindly delete an arbitrary caller-supplied exe_path or Applications\<exe>
    // when Lumina was not actually installed there!
    let recorded = read_recorded_install_state(root);
    let owned_exe = recorded.exe_path.clone().or_else(|| {
        // Only honor caller-supplied hint if Lumina's own ProgID or Software\LuminaViewer exists
        // and its command matches — otherwise ignore to avoid deleting third-party entries.
        let _ = exe_path;
        None
    });

    if let Some(ref exe_str) = owned_exe {
        if recorded.owned_applications_key != Some(false) {
            if let Some(app_name) = recorded
                .exe_name
                .as_deref()
                .or_else(|| Path::new(exe_str).file_name().and_then(|s| s.to_str()))
            {
                cleanup_owned_applications_key(root, app_name, exe_str);
            }
        }
        delete_mui_cache_for_exe(root, exe_str);
    }

    let _ = root.delete_subkey_all(format!(r"Software\Classes\{PROG_ID}"));
    let _ = root.delete_subkey_all(r"Software\LuminaViewer");

    if let Ok(reg_apps) =
        root.open_subkey_with_flags(r"Software\RegisteredApplications", KEY_SET_VALUE)
    {
        let _ = reg_apps.delete_value("LuminaViewer");
    }

    for ext in SUPPORTED_EXTENSIONS {
        let dot_ext = format!(".{ext}");
        if let Ok(k) = root.open_subkey_with_flags(
            format!(r"Software\Classes\{dot_ext}\OpenWithProgids"),
            KEY_SET_VALUE,
        ) {
            let _ = k.delete_value(PROG_ID);
        }
        if let Ok(k) = root.open_subkey_with_flags(
            format!(
                r"Software\Microsoft\Windows\CurrentVersion\Explorer\FileExts\{dot_ext}\OpenWithProgids"
            ),
            KEY_SET_VALUE,
        ) {
            let _ = k.delete_value(PROG_ID);
        }
    }

    Ok(())
}

pub fn register_windows_file_associations() -> Result<(), String> {
    #[cfg(windows)]
    {
        use windows::Win32::UI::Shell::{SHCNE_ASSOCCHANGED, SHCNF_IDLIST, SHChangeNotify};
        use winreg::RegKey;
        use winreg::enums::HKEY_CURRENT_USER;

        let exe_path = std::env::current_exe().map_err(|e| format!("无法获取当前程序路径: {e}"))?;
        let hkcu = RegKey::predef(HKEY_CURRENT_USER);
        register_file_associations_under(&hkcu, &exe_path)?;

        unsafe {
            SHChangeNotify(SHCNE_ASSOCCHANGED, SHCNF_IDLIST, None, None);
        }
        Ok(())
    }
    #[cfg(not(windows))]
    {
        Err("仅支持 Windows".to_string())
    }
}

pub fn open_windows_default_apps() -> Result<(), String> {
    #[cfg(windows)]
    {
        register_windows_file_associations()?;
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

    use super::{AsyncSender, IpcCommand};

    const PIPE_NAME: &str = r"\\.\pipe\LuminaImageViewerSingleInstanceV1";

    fn to_wide(s: &str) -> Vec<u16> {
        OsStr::new(s)
            .encode_wide()
            .chain(std::iter::once(0))
            .collect()
    }

    pub fn try_forward_to_existing(path: Option<&Path>, quit_existing: bool) -> bool {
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
            let payload = if quit_existing {
                String::from("__QUIT__")
            } else {
                match path {
                    Some(p) => {
                        // Convert relative paths to absolute in sender's CWD before forwarding
                        let abs = if p.is_absolute() {
                            p.to_path_buf()
                        } else {
                            std::env::current_dir()
                                .map(|cwd| cwd.join(p))
                                .unwrap_or_else(|_| p.to_path_buf())
                        };
                        crate::folder::strip_verbatim_prefix(&abs)
                            .to_string_lossy()
                            .into_owned()
                    }
                    None => String::from("__FOCUS__"),
                }
            };
            let bytes = payload.as_bytes();
            let mut written = 0u32;
            let ok = WriteFile(handle, Some(bytes), Some(&mut written), None).is_ok();
            let _ = FlushFileBuffers(handle);
            let _ = CloseHandle(handle);
            ok
        }
    }

    pub fn spawn_ipc_listener(tx: AsyncSender<IpcCommand>) {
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
                                let cmd = if msg.is_empty() || msg == "__FOCUS__" {
                                    IpcCommand::Show
                                } else if msg == "__QUIT__" {
                                    IpcCommand::Quit
                                } else {
                                    IpcCommand::Open(PathBuf::from(msg))
                                };
                                if !tx.send(cmd) {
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
        single_instance::try_forward_to_existing(path, false)
    }
    #[cfg(not(windows))]
    {
        let _ = path;
        false
    }
}

pub fn try_quit_existing_instance() -> bool {
    #[cfg(windows)]
    {
        single_instance::try_forward_to_existing(None, true)
    }
    #[cfg(not(windows))]
    {
        false
    }
}

pub fn spawn_ipc_listener(tx: AsyncSender<IpcCommand>) {
    #[cfg(windows)]
    {
        single_instance::spawn_ipc_listener(tx);
    }
    #[cfg(not(windows))]
    {
        let _ = tx;
    }
}

/// Native Windows Explorer string comparison (`StrCmpLogicalW`) supporting natural numbers
/// and Windows locale/pinyin collation.
pub fn compare_names_windows(a: &str, b: &str) -> std::cmp::Ordering {
    #[cfg(windows)]
    {
        use std::ffi::OsStr;
        use std::os::windows::ffi::OsStrExt;
        use windows::Win32::UI::Shell::StrCmpLogicalW;
        use windows::core::PCWSTR;

        let wa: Vec<u16> = OsStr::new(a)
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();
        let wb: Vec<u16> = OsStr::new(b)
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();
        let cmp = unsafe { StrCmpLogicalW(PCWSTR(wa.as_ptr()), PCWSTR(wb.as_ptr())) };
        cmp.cmp(&0)
    }
    #[cfg(not(windows))]
    {
        crate::folder::natural_cmp(a, b)
    }
}

/// Queries any open Windows File Explorer window displaying `target_dir` (or containing `target_file`)
/// via `IShellWindows` + `IFolderView2::Items(SVGIO_ALLVIEW | SVGIO_FLAG_VIEWORDER)` so navigation
/// matches Explorer's exact live sort & grouping order.
pub fn query_explorer_view_order(
    target_dir: &Path,
    target_file: Option<&Path>,
) -> Option<Vec<PathBuf>> {
    #[cfg(windows)]
    {
        use windows::Win32::System::Com::{
            CLSCTX_ALL, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree,
            CoUninitialize, IServiceProvider,
        };
        use windows::Win32::System::Variant::VARIANT;
        use windows::Win32::UI::Shell::{
            _SVGIO, IFolderView2, IShellBrowser, IShellItemArray, IShellWindows,
            SID_STopLevelBrowser, SIGDN_FILESYSPATH, SVGIO_ALLVIEW, SVGIO_FLAG_VIEWORDER,
            ShellWindows,
        };
        use windows::core::Interface;

        let target_dir_norm = crate::folder::strip_verbatim_prefix(target_dir)
            .to_string_lossy()
            .trim_end_matches(['\\', '/'])
            .to_lowercase();
        let target_file_norm = target_file.map(|p| {
            crate::folder::strip_verbatim_prefix(p)
                .to_string_lossy()
                .to_lowercase()
        });

        unsafe {
            let hr = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
            let should_uninit = hr.is_ok();

            let result = (|| -> Option<Vec<PathBuf>> {
                let shell_windows: IShellWindows =
                    CoCreateInstance(&ShellWindows, None, CLSCTX_ALL).ok()?;
                let count = shell_windows.Count().ok()?;
                for idx in 0..count {
                    let Ok(disp) = shell_windows.Item(&VARIANT::from(idx)) else {
                        continue;
                    };
                    let Ok(sp) = disp.cast::<IServiceProvider>() else {
                        continue;
                    };
                    let Ok(browser) = sp.QueryService::<IShellBrowser>(&SID_STopLevelBrowser)
                    else {
                        continue;
                    };
                    let Ok(shell_view) = browser.QueryActiveShellView() else {
                        continue;
                    };
                    let Ok(folder_view) = shell_view.cast::<IFolderView2>() else {
                        continue;
                    };
                    let flags = _SVGIO(SVGIO_ALLVIEW.0 | SVGIO_FLAG_VIEWORDER.0);
                    let Ok(item_array) = folder_view.Items::<IShellItemArray>(flags) else {
                        continue;
                    };
                    let Ok(item_count) = item_array.GetCount() else {
                        continue;
                    };
                    if item_count == 0 {
                        continue;
                    }

                    let mut image_paths = Vec::new();
                    let mut matched = false;

                    for item_idx in 0..item_count {
                        let Ok(item) = item_array.GetItemAt(item_idx) else {
                            continue;
                        };
                        let Ok(pwstr) = item.GetDisplayName(SIGDN_FILESYSPATH) else {
                            continue;
                        };
                        let path_str = pwstr.to_string().unwrap_or_default();
                        CoTaskMemFree(Some(pwstr.0 as *const _));
                        if path_str.is_empty() {
                            continue;
                        }
                        let pb = crate::folder::strip_verbatim_prefix(Path::new(&path_str));
                        if let Some(ref tf) = target_file_norm {
                            if pb.to_string_lossy().to_lowercase() == *tf {
                                matched = true;
                            }
                        } else if let Some(parent) = pb.parent() {
                            if parent
                                .to_string_lossy()
                                .trim_end_matches(['\\', '/'])
                                .to_lowercase()
                                == target_dir_norm
                            {
                                matched = true;
                            }
                        }

                        if crate::folder::is_supported_image(&pb) && pb.is_file() {
                            image_paths.push(pb);
                        }
                    }

                    if matched && !image_paths.is_empty() {
                        return Some(image_paths);
                    }
                }
                None
            })();

            if should_uninit {
                CoUninitialize();
            }
            result
        }
    }
    #[cfg(not(windows))]
    {
        let _ = (target_dir, target_file);
        None
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;
    use winreg::RegKey;
    use winreg::enums::{HKEY_CURRENT_USER, REG_BINARY, REG_DWORD, REG_NONE, REG_SZ};

    #[test]
    fn test_register_and_unregister_preserves_shared_registry_keys() {
        let hkcu = RegKey::predef(HKEY_CURRENT_USER);
        let sandbox_path = format!(
            r"Software\LuminaViewerTestSandbox_Rust_{}",
            std::process::id()
        );
        let _ = hkcu.delete_subkey_all(&sandbox_path);

        let (sandbox, _) = hkcu.create_subkey(&sandbox_path).expect("create sandbox");

        // Pre-populate shared keys with other applications' values, types, and nested subkeys
        let (reg_apps, _) = sandbox
            .create_subkey(r"Software\RegisteredApplications")
            .unwrap();
        reg_apps
            .set_value("OtherPhotoApp", &r"Software\OtherPhotoApp\Capabilities")
            .unwrap();
        reg_apps.set_value("OtherDword", &42u32).unwrap();
        let (other_sub, _) = reg_apps.create_subkey("OtherNestedSubkey").unwrap();
        other_sub.set_value("KeepMe", &"yes").unwrap();

        let (mui, _) = sandbox
            .create_subkey(
                r"Software\Classes\Local Settings\Software\Microsoft\Windows\Shell\MuiCache",
            )
            .unwrap();
        mui.set_value(r"C:\Other\app.exe.FriendlyAppName", &"Other App")
            .unwrap();

        let (cls_ow, _) = sandbox
            .create_subkey(r"Software\Classes\.png\OpenWithProgids")
            .unwrap();
        cls_ow.set_value("WPS.PIC.png", &"").unwrap();
        cls_ow
            .set_raw_value(
                "OtherBinProgId",
                &winreg::RegValue {
                    vtype: REG_BINARY,
                    bytes: std::borrow::Cow::Borrowed(&[1, 2, 3]),
                },
            )
            .unwrap();

        let (exp_ow, _) = sandbox
            .create_subkey(
                r"Software\Microsoft\Windows\CurrentVersion\Explorer\FileExts\.png\OpenWithProgids",
            )
            .unwrap();
        exp_ow
            .set_raw_value(
                "WorkBuddy.image",
                &winreg::RegValue {
                    vtype: REG_NONE,
                    bytes: std::borrow::Cow::Borrowed(&[]),
                },
            )
            .unwrap();

        let fake_exe = Path::new(r"C:\TestDir\lumina-viewer.exe");

        // Install TWICE to verify idempotency and non-destructive writes
        register_file_associations_under(&sandbox, fake_exe).expect("first install");
        register_file_associations_under(&sandbox, fake_exe).expect("second install");

        // Verify Lumina values exist
        assert_eq!(
            reg_apps.get_value::<String, _>("LuminaViewer").unwrap(),
            r"Software\LuminaViewer\Capabilities"
        );
        assert_eq!(
            mui.get_value::<String, _>(r"C:\TestDir\lumina-viewer.exe.FriendlyAppName")
                .unwrap(),
            "Lumina Image Viewer"
        );
        assert_eq!(
            cls_ow.get_raw_value("LuminaViewer.Image").unwrap().vtype,
            REG_NONE
        );
        assert_eq!(
            exp_ow.get_raw_value("LuminaViewer.Image").unwrap().vtype,
            REG_NONE
        );

        // Verify pre-existing values, types, and subkeys remain untouched
        assert_eq!(
            reg_apps.get_raw_value("OtherPhotoApp").unwrap().vtype,
            REG_SZ
        );
        assert_eq!(
            reg_apps.get_value::<String, _>("OtherPhotoApp").unwrap(),
            r"Software\OtherPhotoApp\Capabilities"
        );
        assert_eq!(
            reg_apps.get_raw_value("OtherDword").unwrap().vtype,
            REG_DWORD
        );
        assert_eq!(reg_apps.get_value::<u32, _>("OtherDword").unwrap(), 42);
        assert_eq!(
            reg_apps
                .open_subkey("OtherNestedSubkey")
                .unwrap()
                .get_value::<String, _>("KeepMe")
                .unwrap(),
            "yes"
        );
        assert_eq!(
            mui.get_value::<String, _>(r"C:\Other\app.exe.FriendlyAppName")
                .unwrap(),
            "Other App"
        );
        assert_eq!(cls_ow.get_value::<String, _>("WPS.PIC.png").unwrap(), "");
        let bin = cls_ow.get_raw_value("OtherBinProgId").unwrap();
        assert_eq!(bin.vtype, REG_BINARY);
        assert_eq!(bin.bytes.as_ref(), &[1, 2, 3]);
        assert_eq!(
            exp_ow.get_raw_value("WorkBuddy.image").unwrap().vtype,
            REG_NONE
        );

        // Uninstall and verify ONLY Lumina's entries are removed
        unregister_file_associations_under(&sandbox, None).expect("uninstall");

        assert!(reg_apps.get_raw_value("LuminaViewer").is_err());
        assert!(
            mui.get_raw_value(r"C:\TestDir\lumina-viewer.exe.FriendlyAppName")
                .is_err()
        );
        assert!(cls_ow.get_raw_value("LuminaViewer.Image").is_err());
        assert!(exp_ow.get_raw_value("LuminaViewer.Image").is_err());
        assert!(
            sandbox
                .open_subkey(r"Software\Classes\LuminaViewer.Image")
                .is_err()
        );
        assert!(sandbox.open_subkey(r"Software\LuminaViewer").is_err());

        // Pre-existing third-party entries STILL intact after uninstall
        assert_eq!(
            reg_apps.get_value::<String, _>("OtherPhotoApp").unwrap(),
            r"Software\OtherPhotoApp\Capabilities"
        );
        assert_eq!(reg_apps.get_value::<u32, _>("OtherDword").unwrap(), 42);
        assert_eq!(
            reg_apps
                .open_subkey("OtherNestedSubkey")
                .unwrap()
                .get_value::<String, _>("KeepMe")
                .unwrap(),
            "yes"
        );
        assert_eq!(
            mui.get_value::<String, _>(r"C:\Other\app.exe.FriendlyAppName")
                .unwrap(),
            "Other App"
        );
        assert_eq!(cls_ow.get_value::<String, _>("WPS.PIC.png").unwrap(), "");
        let bin_after = cls_ow.get_raw_value("OtherBinProgId").unwrap();
        assert_eq!(bin_after.vtype, REG_BINARY);
        assert_eq!(bin_after.bytes.as_ref(), &[1, 2, 3]);
        assert_eq!(
            exp_ow.get_raw_value("WorkBuddy.image").unwrap().vtype,
            REG_NONE
        );

        drop(exp_ow);
        drop(cls_ow);
        drop(mui);
        drop(other_sub);
        drop(reg_apps);
        drop(sandbox);
        let _ = hkcu.delete_subkey_all(&sandbox_path);
    }

    #[test]
    fn test_async_channel_event_driven_waker_and_fifo() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::task::{RawWaker, RawWakerVTable};

        static WAKE_COUNT: AtomicUsize = AtomicUsize::new(0);
        unsafe fn clone(_: *const ()) -> RawWaker {
            RawWaker::new(std::ptr::null(), &VTABLE)
        }
        unsafe fn wake(_: *const ()) {
            WAKE_COUNT.fetch_add(1, Ordering::SeqCst);
        }
        unsafe fn wake_by_ref(_: *const ()) {
            WAKE_COUNT.fetch_add(1, Ordering::SeqCst);
        }
        unsafe fn drop_w(_: *const ()) {}
        static VTABLE: RawWakerVTable = RawWakerVTable::new(clone, wake, wake_by_ref, drop_w);

        WAKE_COUNT.store(0, Ordering::SeqCst);
        let (tx, rx) = async_channel::<IpcCommand>();
        let waker = unsafe { Waker::from_raw(RawWaker::new(std::ptr::null(), &VTABLE)) };
        let mut cx = Context::from_waker(&waker);

        let mut fut = rx.recv();
        assert!(matches!(Pin::new(&mut fut).poll(&mut cx), Poll::Pending));
        assert_eq!(WAKE_COUNT.load(Ordering::SeqCst), 0);

        assert!(tx.send(IpcCommand::Show));
        assert_eq!(WAKE_COUNT.load(Ordering::SeqCst), 1);
        assert_eq!(
            Pin::new(&mut fut).poll(&mut cx),
            Poll::Ready(Some(IpcCommand::Show))
        );

        assert!(tx.send(IpcCommand::Open(PathBuf::from("a.png"))));
        assert!(tx.send(IpcCommand::Quit));
        assert_eq!(
            rx.try_recv(),
            Some(IpcCommand::Open(PathBuf::from("a.png")))
        );
        assert_eq!(rx.try_recv(), Some(IpcCommand::Quit));
    }

    #[cfg(windows)]
    #[test]
    fn test_r2_03_same_basename_conflict_takeover_and_migration_preserve_third_party() {
        use winreg::RegKey;
        use winreg::enums::HKEY_CURRENT_USER;

        struct SandboxGuard(String);
        impl Drop for SandboxGuard {
            fn drop(&mut self) {
                let hkcu = RegKey::predef(HKEY_CURRENT_USER);
                let _ = hkcu.delete_subkey_all(&self.0);
            }
        }

        let hkcu = RegKey::predef(HKEY_CURRENT_USER);
        let sandbox_path = format!(
            r"Software\LuminaViewer_TestR203_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        );
        let _ = hkcu.delete_subkey_all(&sandbox_path);
        let _guard = SandboxGuard(sandbox_path.clone());
        let (sandbox, _) = hkcu.create_subkey(&sandbox_path).unwrap();

        // Pre-seed third-party app using same basename `viewer.exe` with extra attr & subkey
        let third_exe = r"C:\ThirdParty\viewer.exe";
        let third_cmd = format!("\"{third_exe}\" \"%1\"");
        let third_edit = format!("\"{third_exe}\" --edit \"%1\"");
        {
            let (third_app, _) = sandbox
                .create_subkey(r"Software\Classes\Applications\viewer.exe")
                .unwrap();
            third_app
                .set_value("FriendlyAppName", &"ThirdParty Viewer")
                .unwrap();
            third_app.set_value("ThirdPartyAttr", &"keep-me").unwrap();
            let (third_open_cmd, _) = third_app.create_subkey(r"shell\open\command").unwrap();
            third_open_cmd.set_value("", &third_cmd).unwrap();
            let (third_edit_cmd, _) = third_app.create_subkey(r"shell\edit\command").unwrap();
            third_edit_cmd.set_value("", &third_edit).unwrap();
            let (mui, _) = sandbox
                .create_subkey(
                    r"Software\Classes\Local Settings\Software\Microsoft\Windows\Shell\MuiCache",
                )
                .unwrap();
            mui.set_value(format!("{third_exe}.FriendlyAppName"), &"ThirdParty Viewer")
                .unwrap();
        }

        // Case 1: Uninstall when Lumina was NEVER installed, erroneously passing third-party path
        unregister_file_associations_under(&sandbox, Some(Path::new(third_exe)))
            .expect("uninstall when not installed");
        assert_eq!(
            sandbox
                .open_subkey(r"Software\Classes\Applications\viewer.exe\shell\open\command")
                .unwrap()
                .get_value::<String, _>("")
                .unwrap(),
            third_cmd
        );
        assert_eq!(
            sandbox
                .open_subkey(
                    r"Software\Classes\Local Settings\Software\Microsoft\Windows\Shell\MuiCache"
                )
                .unwrap()
                .get_value::<String, _>(format!("{third_exe}.FriendlyAppName"))
                .unwrap(),
            "ThirdParty Viewer"
        );

        // Case 2: Install renamed portable Lumina `viewer.exe` while third-party owns `viewer.exe`
        let lumina_renamed = Path::new(r"C:\LuminaPortable\viewer.exe");
        register_file_associations_under(&sandbox, lumina_renamed).expect("renamed install");
        assert_eq!(
            sandbox
                .open_subkey(r"Software\Classes\Applications\viewer.exe\shell\open\command")
                .unwrap()
                .get_value::<String, _>("")
                .unwrap(),
            third_cmd
        );
        assert_eq!(
            sandbox
                .open_subkey(r"Software\Classes\Applications\viewer.exe")
                .unwrap()
                .get_value::<String, _>("ThirdPartyAttr")
                .unwrap(),
            "keep-me"
        );
        assert_eq!(
            sandbox
                .open_subkey(r"Software\Classes\Applications\viewer.exe\shell\edit\command")
                .unwrap()
                .get_value::<String, _>("")
                .unwrap(),
            third_edit
        );
        assert_eq!(
            sandbox
                .open_subkey(r"Software\LuminaViewer\InstallState")
                .unwrap()
                .get_value::<String, _>("OwnedApplicationsKey")
                .unwrap(),
            "0"
        );
        // Uninstall removes Lumina's ProgID/MuiCache while leaving third-party Applications\viewer.exe intact
        unregister_file_associations_under(&sandbox, Some(lumina_renamed))
            .expect("uninstall renamed");
        assert!(
            sandbox
                .open_subkey(r"Software\Classes\LuminaViewer.Image")
                .is_err()
        );
        assert_eq!(
            sandbox
                .open_subkey(r"Software\Classes\Applications\viewer.exe\shell\open\command")
                .unwrap()
                .get_value::<String, _>("")
                .unwrap(),
            third_cmd
        );

        // Case 3: Install Lumina cleanly (`myviewer.exe`), then third party takes over open command
        let lumina_v1 = Path::new(r"C:\LuminaV1\myviewer.exe");
        register_file_associations_under(&sandbox, lumina_v1).expect("install v1");
        assert_eq!(
            sandbox
                .open_subkey(r"Software\LuminaViewer\InstallState")
                .unwrap()
                .get_value::<String, _>("OwnedApplicationsKey")
                .unwrap(),
            "1"
        );
        let takeover_cmd = r#""C:\OtherApp\myviewer.exe" "%1""#;
        {
            let (k, _) = sandbox
                .create_subkey(r"Software\Classes\Applications\myviewer.exe\shell\open\command")
                .unwrap();
            k.set_value("", &takeover_cmd).unwrap();
            let (app, _) = sandbox
                .create_subkey(r"Software\Classes\Applications\myviewer.exe")
                .unwrap();
            app.set_value("TakeoverProp", &"yes").unwrap();
        }
        unregister_file_associations_under(&sandbox, None).expect("uninstall after takeover");
        assert_eq!(
            sandbox
                .open_subkey(r"Software\Classes\Applications\myviewer.exe\shell\open\command")
                .unwrap()
                .get_value::<String, _>("")
                .unwrap(),
            takeover_cmd
        );
        assert_eq!(
            sandbox
                .open_subkey(r"Software\Classes\Applications\myviewer.exe")
                .unwrap()
                .get_value::<String, _>("TakeoverProp")
                .unwrap(),
            "yes"
        );

        // Case 4: Install at old path -> migrate to new path (different dir & filename) ->
        //         old MuiCache & old owned Applications key cleaned, new ones written,
        //         and extra third-party attr/subkey added under new key survives surgical uninstall!
        let old_exe = Path::new(r"C:\LuminaOld\lumina-old.exe");
        let new_exe = Path::new(r"C:\LuminaNew\lumina-new.exe");
        register_file_associations_under(&sandbox, old_exe).expect("install old");
        register_file_associations_under(&sandbox, new_exe).expect("migrate new");

        let mui = sandbox
            .open_subkey(
                r"Software\Classes\Local Settings\Software\Microsoft\Windows\Shell\MuiCache",
            )
            .unwrap();
        assert!(
            mui.get_raw_value(r"C:\LuminaOld\lumina-old.exe.FriendlyAppName")
                .is_err(),
            "old MuiCache FriendlyAppName must be cleaned on migration"
        );
        assert!(
            mui.get_raw_value(r"C:\LuminaOld\lumina-old.exe.ApplicationCompany")
                .is_err(),
            "old MuiCache ApplicationCompany must be cleaned on migration"
        );
        assert_eq!(
            mui.get_value::<String, _>(r"C:\LuminaNew\lumina-new.exe.FriendlyAppName")
                .unwrap(),
            "Lumina Image Viewer"
        );
        assert!(
            sandbox
                .open_subkey(r"Software\Classes\Applications\lumina-old.exe")
                .is_err(),
            "old owned Applications key should be pruned on rename migration"
        );
        assert_eq!(
            mui.get_value::<String, _>(format!("{third_exe}.FriendlyAppName"))
                .unwrap(),
            "ThirdParty Viewer"
        );

        // Add third-party extra attr + subkey to Lumina-owned Applications\lumina-new.exe
        {
            let (app, _) = sandbox
                .create_subkey(r"Software\Classes\Applications\lumina-new.exe")
                .unwrap();
            app.set_value("ShellExtensionProp", &"preserve").unwrap();
            let (extra, _) = app.create_subkey(r"shell\custom\command").unwrap();
            extra.set_value("", &"custom.exe %1").unwrap();
        }
        unregister_file_associations_under(&sandbox, None).expect("surgical uninstall");
        // Lumina's open command is removed, while third-party attr & shell\custom survive!
        assert!(
            sandbox
                .open_subkey(r"Software\Classes\Applications\lumina-new.exe\shell\open\command")
                .is_err()
        );
        assert_eq!(
            sandbox
                .open_subkey(r"Software\Classes\Applications\lumina-new.exe")
                .unwrap()
                .get_value::<String, _>("ShellExtensionProp")
                .unwrap(),
            "preserve"
        );
        assert_eq!(
            sandbox
                .open_subkey(r"Software\Classes\Applications\lumina-new.exe\shell\custom\command")
                .unwrap()
                .get_value::<String, _>("")
                .unwrap(),
            "custom.exe %1"
        );
    }
}
