#[cfg(windows)]
mod win_tray {
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicIsize, Ordering};
    use std::thread;

    use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::UI::Shell::{
        NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NOTIFYICONDATAW, Shell_NotifyIconW,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        AppendMenuW, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyMenu, DestroyWindow,
        DispatchMessageW, GWLP_USERDATA, GetCursorPos, GetMessageW, GetWindowLongPtrW,
        IDI_APPLICATION, LoadIconW, MF_STRING, MSG, PostMessageW, PostQuitMessage, RegisterClassW,
        SetForegroundWindow, SetWindowLongPtrW, TPM_BOTTOMALIGN, TPM_LEFTALIGN, TPM_RETURNCMD,
        TrackPopupMenu, TranslateMessage, WINDOW_EX_STYLE, WINDOW_STYLE, WM_APP, WM_CLOSE,
        WM_DESTROY, WM_LBUTTONDBLCLK, WM_LBUTTONUP, WM_NULL, WM_RBUTTONUP, WNDCLASSW,
    };
    use windows::core::PCWSTR;

    use crate::windows_integration::{AsyncSender, IpcCommand};

    const WM_TRAYICON: u32 = WM_APP + 42;
    const TRAY_UID: u32 = 1;
    const CMD_SHOW: u32 = 1001;
    const CMD_QUIT: u32 = 1002;

    fn to_wide(s: &str) -> Vec<u16> {
        OsStr::new(s)
            .encode_wide()
            .chain(std::iter::once(0))
            .collect()
    }

    struct TrayCallbackState {
        tx: AsyncSender<IpcCommand>,
    }

    pub struct TrayHandle {
        hwnd: Arc<AtomicIsize>,
    }

    impl TrayHandle {
        pub fn spawn(tx: AsyncSender<IpcCommand>) -> Self {
            let hwnd_slot = Arc::new(AtomicIsize::new(0));
            let hwnd_for_thread = hwnd_slot.clone();

            thread::Builder::new()
                .name("lumina-tray".into())
                .spawn(move || unsafe {
                    let Ok(hmodule) = GetModuleHandleW(None) else {
                        return;
                    };
                    let class_name = to_wide("LuminaViewerTrayMsgClass");
                    let wc = WNDCLASSW {
                        lpfnWndProc: Some(tray_wnd_proc),
                        hInstance: hmodule.into(),
                        lpszClassName: PCWSTR(class_name.as_ptr()),
                        ..Default::default()
                    };
                    let _ = RegisterClassW(&wc);

                    let Ok(hwnd) = CreateWindowExW(
                        WINDOW_EX_STYLE(0),
                        PCWSTR(class_name.as_ptr()),
                        PCWSTR(to_wide("Lumina Tray").as_ptr()),
                        WINDOW_STYLE(0),
                        0,
                        0,
                        0,
                        0,
                        None,
                        None,
                        Some(hmodule.into()),
                        None,
                    ) else {
                        return;
                    };

                    let state = Box::new(TrayCallbackState { tx });
                    let state_ptr = Box::into_raw(state);
                    SetWindowLongPtrW(hwnd, GWLP_USERDATA, state_ptr as isize);
                    hwnd_for_thread.store(hwnd.0 as isize, Ordering::SeqCst);

                    // Load embedded icon resource ID 1 (from assets/app.rc), fallback to default icon
                    let hicon = LoadIconW(Some(hmodule.into()), PCWSTR(1 as *const u16))
                        .or_else(|_| LoadIconW(None, IDI_APPLICATION))
                        .unwrap_or_default();

                    let mut nid = NOTIFYICONDATAW {
                        cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
                        hWnd: hwnd,
                        uID: TRAY_UID,
                        uFlags: NIF_ICON | NIF_MESSAGE | NIF_TIP,
                        uCallbackMessage: WM_TRAYICON,
                        hIcon: hicon,
                        ..Default::default()
                    };
                    let tip = to_wide("Lumina Image Viewer（秒开常驻）");
                    let copy_len = tip.len().min(nid.szTip.len());
                    nid.szTip[..copy_len].copy_from_slice(&tip[..copy_len]);

                    let _ = Shell_NotifyIconW(NIM_ADD, &nid);

                    let mut msg = MSG::default();
                    while GetMessageW(&mut msg, None, 0, 0).as_bool() {
                        let _ = TranslateMessage(&msg);
                        DispatchMessageW(&msg);
                    }

                    let _ = Shell_NotifyIconW(NIM_DELETE, &nid);
                    hwnd_for_thread.store(0, Ordering::SeqCst);

                    // Reclaim boxed state after message loop ends
                    let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut TrayCallbackState;
                    if !ptr.is_null() {
                        SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                        drop(Box::from_raw(ptr));
                    }
                })
                .ok();

            Self { hwnd: hwnd_slot }
        }
    }

    impl Drop for TrayHandle {
        fn drop(&mut self) {
            let raw = self.hwnd.swap(0, Ordering::SeqCst);
            if raw != 0 {
                unsafe {
                    let _ = PostMessageW(
                        Some(HWND(raw as *mut _)),
                        WM_CLOSE,
                        WPARAM::default(),
                        LPARAM::default(),
                    );
                }
            }
        }
    }

    unsafe extern "system" fn tray_wnd_proc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        match msg {
            WM_TRAYICON => {
                let event = (lparam.0 & 0xFFFF) as u32;
                let state_ptr =
                    unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *const TrayCallbackState;
                if !state_ptr.is_null() {
                    let state = unsafe { &*state_ptr };
                    match event {
                        WM_LBUTTONUP | WM_LBUTTONDBLCLK => {
                            state.tx.send(IpcCommand::Show);
                        }
                        WM_RBUTTONUP => unsafe {
                            if let Ok(menu) = CreatePopupMenu() {
                                let open_label = to_wide("打开 Lumina 窗口");
                                let quit_label = to_wide("退出 Lumina（彻底关闭）");
                                let _ = AppendMenuW(
                                    menu,
                                    MF_STRING,
                                    CMD_SHOW as usize,
                                    PCWSTR(open_label.as_ptr()),
                                );
                                let _ = AppendMenuW(
                                    menu,
                                    MF_STRING,
                                    CMD_QUIT as usize,
                                    PCWSTR(quit_label.as_ptr()),
                                );
                                let mut pt = POINT::default();
                                let _ = GetCursorPos(&mut pt);
                                let _ = SetForegroundWindow(hwnd);
                                let selected = TrackPopupMenu(
                                    menu,
                                    TPM_RETURNCMD | TPM_LEFTALIGN | TPM_BOTTOMALIGN,
                                    pt.x,
                                    pt.y,
                                    Some(0),
                                    hwnd,
                                    None,
                                );
                                let _ = PostMessageW(
                                    Some(hwnd),
                                    WM_NULL,
                                    WPARAM::default(),
                                    LPARAM::default(),
                                );
                                let _ = DestroyMenu(menu);
                                match selected.0 as u32 {
                                    CMD_SHOW => {
                                        let _ = state.tx.send(IpcCommand::Show);
                                    }
                                    CMD_QUIT => {
                                        let _ = state.tx.send(IpcCommand::Quit);
                                    }
                                    _ => {}
                                }
                            }
                        },
                        _ => {}
                    }
                }
                LRESULT(0)
            }
            WM_CLOSE => {
                unsafe {
                    let _ = DestroyWindow(hwnd);
                }
                LRESULT(0)
            }
            WM_DESTROY => {
                unsafe {
                    PostQuitMessage(0);
                }
                LRESULT(0)
            }
            _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
        }
    }
}

#[cfg(windows)]
pub use win_tray::TrayHandle;

#[cfg(not(windows))]
pub struct TrayHandle;

#[cfg(not(windows))]
impl TrayHandle {
    pub fn spawn(
        _tx: crate::windows_integration::AsyncSender<crate::windows_integration::IpcCommand>,
    ) -> Self {
        Self
    }
}
