//! System-tray icon + global hotkey (Ctrl+Alt+V) on Windows.
//!
//! A hidden Win32 window on its own thread owns a message loop:
//! * `WM_HOTKEY` (Ctrl+Alt+V) and tray left-click → toggle the gate
//! * tray right-click → popup menu (Toggle listening…, Exit)
//! * Exit → `PipelineMsg::Shutdown`
//!
//! On non-Windows there is no tray; `spawn_tray` returns `None` and
//! main.rs falls back to a stdin gate thread ("toggle" / "quit").

use crate::pipeline::PipelineMsg;
use std::sync::mpsc::SyncSender;

#[cfg(windows)]
pub fn spawn_tray(tx: SyncSender<PipelineMsg>) -> Option<std::thread::JoinHandle<()>> {
    std::thread::Builder::new()
        .name("tray".to_string())
        .spawn(move || imp::run(tx))
        .ok()
}

#[cfg(not(windows))]
pub fn spawn_tray(_tx: SyncSender<PipelineMsg>) -> Option<std::thread::JoinHandle<()>> {
    None
}

#[cfg(windows)]
mod imp {
    use super::PipelineMsg;
    use std::ffi::c_void;
    use std::sync::{mpsc::SyncSender, Mutex};

    type Hwnd = *mut c_void;
    type Hinstance = *mut c_void;
    type Hmenu = *mut c_void;

    const WM_DESTROY: u32 = 0x0002;
    const WM_CLOSE: u32 = 0x0010;
    const WM_USER: u32 = 0x0400;
    const WM_TRAY: u32 = WM_USER + 1;
    const WM_HOTKEY: u32 = 0x0312;
    const WM_LBUTTONUP: u32 = 0x0202;
    const WM_RBUTTONUP: u32 = 0x0201;

    const NIM_ADD: u32 = 0;
    const NIM_DELETE: u32 = 2;
    const NIF_MESSAGE: u32 = 0x0001;
    const NIF_ICON: u32 = 0x0002;
    const NIF_TIP: u32 = 0x0004;

    const MOD_ALT: u32 = 0x0001;
    const MOD_CONTROL: u32 = 0x0002;
    const VK_V: i32 = 0x56;

    const MF_STRING: u32 = 0x0000;
    const TPM_RIGHTBUTTON: u32 = 0x0002;
    const TPM_BOTTOMALIGN: u32 = 0x0020;

    const MENU_TOGGLE: usize = 1001;
    const MENU_EXIT: usize = 1002;
    const HOTKEY_TOGGLE: usize = 1;

    // Sender shared with the window procedure (the proc is a plain fn
    // pointer, so it cannot capture). Single tray window per process.
    static TRAY_TX: Mutex<Option<SyncSender<PipelineMsg>>> = Mutex::new(None);

    #[repr(C)]
    struct Point {
        x: i32,
        y: i32,
    }

    #[repr(C)]
    struct Msg {
        hwnd: Hwnd,
        message: u32,
        w_param: usize,
        l_param: isize,
        time: u32,
        pt: Point,
        l_private: u32,
    }

    #[repr(C)]
    struct WndClassW {
        style: u32,
        wnd_proc: Option<unsafe extern "system" fn(Hwnd, u32, usize, isize) -> isize>,
        cb_cls_extra: i32,
        cb_wnd_extra: i32,
        h_instance: Hinstance,
        h_icon: *mut c_void,
        h_cursor: *mut c_void,
        hbr_background: *mut c_void,
        menu_name: *const u16,
        class_name: *const u16,
    }

    #[repr(C)]
    struct Guid {
        data1: u32,
        data2: u16,
        data3: u16,
        data4: [u8; 8],
    }

    #[repr(C)]
    struct NotifyIconDataW {
        cb_size: u32,
        hwnd: Hwnd,
        u_id: u32,
        u_flags: u32,
        u_callback_message: u32,
        h_icon: *mut c_void,
        sz_tip: [u16; 128],
        dw_state: u32,
        dw_state_mask: u32,
        sz_info: [u16; 256],
        u_version: u32,
        sz_info_title: [u16; 64],
        dw_info_flags: u32,
        guid_item: Guid,
        h_balloon_icon: *mut c_void,
    }

    #[link(name = "user32")]
    extern "system" {
        fn RegisterClassW(wnd_class: *const WndClassW) -> u16;
        fn CreateWindowExW(
            ex_style: u32,
            class_name: *const u16,
            window_name: *const u16,
            style: u32,
            x: i32,
            y: i32,
            width: i32,
            height: i32,
            parent: Hwnd,
            menu: Hmenu,
            instance: Hinstance,
            param: *mut c_void,
        ) -> Hwnd;
        fn DestroyWindow(hwnd: Hwnd) -> i32;
        fn DefWindowProcW(hwnd: Hwnd, msg: u32, wparam: usize, lparam: isize) -> isize;
        fn GetMessageW(msg: *mut Msg, hwnd: Hwnd, min: u32, max: u32) -> i32;
        fn TranslateMessage(msg: *const Msg) -> i32;
        fn DispatchMessageW(msg: *const Msg) -> isize;
        fn PostQuitMessage(exit_code: i32);
        fn RegisterHotKey(hwnd: Hwnd, id: i32, modifiers: u32, vk: i32) -> i32;
        fn UnregisterHotKey(hwnd: Hwnd, id: i32) -> i32;
        // NOTE: Shell_NotifyIconW lives in shell32.lib, not user32.lib —
        // it is declared in the separate shell32 block below.
        fn LoadIconW(instance: Hinstance, icon_name: *const u16) -> *mut c_void;
        fn CreatePopupMenu() -> Hmenu;
        fn AppendMenuW(menu: Hmenu, flags: u32, item_id: usize, text: *const u16) -> i32;
        fn TrackPopupMenu(
            menu: Hmenu,
            flags: u32,
            x: i32,
            y: i32,
            reserved: i32,
            hwnd: Hwnd,
            rect: *const c_void,
        ) -> u32;
        fn DestroyMenu(menu: Hmenu) -> i32;
        fn GetCursorPos(point: *mut Point) -> i32;
        fn SetForegroundWindow(hwnd: Hwnd) -> i32;
    }

    #[link(name = "kernel32")]
    extern "system" {
        fn GetModuleHandleW(module_name: *const u16) -> Hinstance;
    }

    #[link(name = "shell32")]
    extern "system" {
        fn Shell_NotifyIconW(op: u32, data: *mut NotifyIconDataW) -> i32;
    }

    fn wide(s: &str) -> Vec<u16> {
        let mut v: Vec<u16> = s.encode_utf16().collect();
        v.push(0);
        v
    }

    fn send_to_pipeline(msg: PipelineMsg) {
        if let Ok(guard) = TRAY_TX.lock() {
            if let Some(tx) = guard.as_ref() {
                let _ = tx.send(msg);
            }
        }
    }

    unsafe extern "system" fn wnd_proc(
        hwnd: Hwnd,
        msg: u32,
        w_param: usize,
        l_param: isize,
    ) -> isize {
        match msg {
            WM_HOTKEY if w_param == HOTKEY_TOGGLE => {
                send_to_pipeline(PipelineMsg::GateToggle);
                0
            }
            WM_TRAY => {
                match l_param as u32 {
                    WM_LBUTTONUP => {
                        send_to_pipeline(PipelineMsg::GateToggle);
                    }
                    WM_RBUTTONUP => {
                        let mut pt = Point { x: 0, y: 0 };
                        GetCursorPos(&mut pt);
                        let menu = CreatePopupMenu();
                        if !menu.is_null() {
                            let toggle = wide("Toggle listening  (Ctrl+Alt+V)");
                            let exit = wide("Exit VoiceControl");
                            AppendMenuW(menu, MF_STRING, MENU_TOGGLE, toggle.as_ptr());
                            AppendMenuW(menu, MF_STRING, MENU_EXIT, exit.as_ptr());
                            // Required for the menu to dismiss correctly.
                            SetForegroundWindow(hwnd);
                            let cmd = TrackPopupMenu(
                                menu,
                                TPM_RIGHTBUTTON | TPM_BOTTOMALIGN,
                                pt.x,
                                pt.y,
                                0,
                                hwnd,
                                std::ptr::null(),
                            );
                            DestroyMenu(menu);
                            if cmd as usize == MENU_TOGGLE {
                                send_to_pipeline(PipelineMsg::GateToggle);
                            } else if cmd as usize == MENU_EXIT {
                                send_to_pipeline(PipelineMsg::Shutdown);
                                DestroyWindow(hwnd);
                            }
                        }
                    }
                    _ => {}
                }
                0
            }
            WM_CLOSE => {
                DestroyWindow(hwnd);
                0
            }
            WM_DESTROY => {
                Shell_NotifyIconW(
                    NIM_DELETE,
                    &mut NotifyIconDataW {
                        cb_size: std::mem::size_of::<NotifyIconDataW>() as u32,
                        hwnd,
                        u_id: 1,
                        u_flags: 0,
                        u_callback_message: 0,
                        h_icon: std::ptr::null_mut(),
                        sz_tip: [0; 128],
                        dw_state: 0,
                        dw_state_mask: 0,
                        sz_info: [0; 256],
                        u_version: 0,
                        sz_info_title: [0; 64],
                        dw_info_flags: 0,
                        guid_item: Guid {
                            data1: 0,
                            data2: 0,
                            data3: 0,
                            data4: [0; 8],
                        },
                        h_balloon_icon: std::ptr::null_mut(),
                    },
                );
                UnregisterHotKey(hwnd, HOTKEY_TOGGLE as i32);
                PostQuitMessage(0);
                0
            }
            _ => DefWindowProcW(hwnd, msg, w_param, l_param),
        }
    }

    pub fn run(tx: SyncSender<PipelineMsg>) {
        {
            let mut guard = TRAY_TX.lock().unwrap();
            *guard = Some(tx);
        }
        let instance = unsafe { GetModuleHandleW(std::ptr::null()) };
        let class_name = wide("VoiceControlTrayWindow");
        let wc = WndClassW {
            style: 0,
            wnd_proc: Some(wnd_proc),
            cb_cls_extra: 0,
            cb_wnd_extra: 0,
            h_instance: instance,
            h_icon: std::ptr::null_mut(),
            h_cursor: std::ptr::null_mut(),
            hbr_background: std::ptr::null_mut(),
            menu_name: std::ptr::null(),
            class_name: class_name.as_ptr(),
        };
        if unsafe { RegisterClassW(&wc) } == 0 {
            eprintln!("[voice-control] WARNING: RegisterClassW failed; tray unavailable");
            return;
        }
        const HWND_MESSAGE: Hwnd = !2usize as Hwnd; // (Hwnd)-3
        let window_name = wide("VoiceControl");
        let hwnd = unsafe {
            CreateWindowExW(
                0,
                class_name.as_ptr(),
                window_name.as_ptr(),
                0,
                0,
                0,
                0,
                0,
                HWND_MESSAGE,
                std::ptr::null_mut(),
                instance,
                std::ptr::null_mut(),
            )
        };
        if hwnd.is_null() {
            eprintln!("[voice-control] WARNING: tray window creation failed");
            return;
        }

        let registered =
            unsafe { RegisterHotKey(hwnd, HOTKEY_TOGGLE as i32, MOD_CONTROL | MOD_ALT, VK_V) };
        if registered == 0 {
            eprintln!(
                "[voice-control] WARNING: Ctrl+Alt+V hotkey registration failed \
                 (already in use?); tray click still works"
            );
        }

        // Load the standard application icon.
        const IDI_APPLICATION: usize = 32512;
        let icon = unsafe { LoadIconW(std::ptr::null_mut(), IDI_APPLICATION as *const u16) };
        let mut nid: NotifyIconDataW = unsafe { std::mem::zeroed() };
        nid.cb_size = std::mem::size_of::<NotifyIconDataW>() as u32;
        nid.hwnd = hwnd;
        nid.u_id = 1;
        nid.u_flags = NIF_MESSAGE | NIF_ICON | NIF_TIP;
        nid.u_callback_message = WM_TRAY;
        nid.h_icon = icon;
        let tip = wide("VoiceControl — Ctrl+Alt+V to talk");
        for (i, c) in tip.iter().take(127).enumerate() {
            nid.sz_tip[i] = *c;
        }
        if unsafe { Shell_NotifyIconW(NIM_ADD, &mut nid) } == 0 {
            eprintln!("[voice-control] WARNING: tray icon could not be added");
        }

        eprintln!("[voice-control] tray ready: press Ctrl+Alt+V or click the tray icon to talk");
        let mut msg: Msg = unsafe { std::mem::zeroed() };
        loop {
            let r = unsafe { GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) };
            if r <= 0 {
                break;
            }
            unsafe {
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
    }
}
