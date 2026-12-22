//! Windows platform helpers: process launch, window lookup/close,
//! process termination, running-state checks, and `SendInput` key
//! chords. Implemented with direct FFI to user32/kernel32 (no `windows`
//! crate dependency to keep the build surface small and auditable).
//!
//! On non-Windows targets every function is a stub returning an
//! "unsupported" error (or `false`/`0`), so the router/executor policy
//! and tests still build and run on Linux/macOS. All of these helpers
//! are called *only* from the executor worker thread — never from the
//! audio or pipeline threads.

#[cfg(windows)]
mod imp {
    use std::ffi::c_void;
    use std::process::Command;

    pub type HWND = *mut c_void;
    pub type HANDLE = *mut c_void;

    const WM_CLOSE: u32 = 0x0010;
    const PROCESS_TERMINATE: u32 = 0x0001;
    const PROCESS_QUERY_LIMITED_INFORMATION: u32 = 0x1000;
    const TH32CS_SNAPPROCESS: u32 = 0x0000_0002;
    const INVALID_HANDLE_VALUE: HANDLE = usize::MAX as HANDLE;
    // SW_MINIMIZE / SW_MAXIMIZE / SW_RESTORE are defined as pub consts
    // further below (re-exported for the executor).

    // INPUT / KEYBDINPUT / MOUSEINPUT for SendInput (x86_64 layout).
    #[derive(Clone, Copy)]
    #[repr(C)]
    struct MouseInput {
        dx: i32,
        dy: i32,
        mouse_data: u32,
        dw_flags: u32,
        time: u32,
        _pad: u32,
        dw_extra_info: usize,
    }

    #[derive(Clone, Copy)]
    #[repr(C)]
    struct KeyboardInput {
        w_vk: u16,
        w_scan: u16,
        dw_flags: u32,
        time: u32,
        _pad: u32,
        dw_extra_info: usize,
    }

    #[repr(C)]
    union InputUnion {
        mi: MouseInput,
        ki: KeyboardInput,
    }

    #[repr(C)]
    struct Input {
        input_type: u32,
        _pad: u32,
        union_: InputUnion,
    }

    #[repr(C)]
    struct ProcessEntry32W {
        dw_size: u32,
        cnt_usage: u32,
        th32_process_id: u32,
        th32_default_heap: usize,
        th32_module_id: u32,
        cnt_threads: u32,
        th32_parent_process_id: u32,
        pc_pri_class_base: i32,
        dw_flags: u32,
        sz_exe_file: [u16; 260],
    }

    #[link(name = "user32")]
    extern "system" {
        fn EnumWindows(
            enum_proc: Option<unsafe extern "system" fn(HWND, isize) -> i32>,
            lparam: isize,
        ) -> i32;
        fn PostMessageW(hwnd: HWND, msg: u32, wparam: usize, lparam: isize) -> i32;
        fn GetWindowThreadProcessId(hwnd: HWND, pid: *mut u32) -> u32;
        fn IsWindow(hwnd: HWND) -> i32;
        fn GetForegroundWindow() -> HWND;
        fn ShowWindow(hwnd: HWND, cmd_show: i32) -> i32;
        fn SendInput(count: u32, inputs: *const Input, size: i32) -> u32;
    }

    #[link(name = "kernel32")]
    extern "system" {
        fn OpenProcess(access: u32, inherit_handle: i32, pid: u32) -> HANDLE;
        fn TerminateProcess(handle: HANDLE, exit_code: u32) -> i32;
        fn CloseHandle(handle: HANDLE) -> i32;
        fn CreateToolhelp32Snapshot(flags: u32, pid: u32) -> HANDLE;
        fn Process32FirstW(snapshot: HANDLE, entry: *mut ProcessEntry32W) -> i32;
        fn Process32NextW(snapshot: HANDLE, entry: *mut ProcessEntry32W) -> i32;
        fn QueryFullProcessImageNameW(
            handle: HANDLE,
            flags: u32,
            buffer: *mut u16,
            size: *mut u32,
        ) -> i32;
    }

    fn wide(s: &str) -> Vec<u16> {
        let mut v: Vec<u16> = s.encode_utf16().collect();
        v.push(0);
        v
    }

    fn file_name_of(path: &str) -> String {
        let p = path.replace('\\', "/");
        p.rsplit('/').next().unwrap_or(&p).to_string()
    }

    /// Launch an allowlisted executable directly (no shell, fixed args
    /// from config). The child is detached into its own process group
    /// so closing our console later does not kill it.
    pub fn launch_app(exe: &str, args: &[String]) -> Result<(), String> {
        use std::os::windows::process::CommandExt;
        const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
        Command::new(exe)
            .args(args)
            .creation_flags(CREATE_NEW_PROCESS_GROUP)
            .spawn()
            .map(|_| ())
            .map_err(|e| format!("failed to launch {exe}: {e}"))
    }

    unsafe extern "system" fn enum_windows_proc(hwnd: HWND, lparam: isize) -> i32 {
        // lparam points to (target_lower_name, &mut Vec<(pid, hwnd_as_usize)>)
        let state = &mut *(lparam as *mut (String, Vec<(u32, usize)>));
        if IsWindow(hwnd) == 0 {
            return 1;
        }
        let mut pid: u32 = 0;
        GetWindowThreadProcessId(hwnd, &mut pid);
        if pid == 0 {
            return 1;
        }
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if handle.is_null() || handle == INVALID_HANDLE_VALUE {
            return 1;
        }
        let mut buf = vec![0u16; 1024];
        let mut size = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(handle, 0, buf.as_mut_ptr(), &mut size);
        CloseHandle(handle);
        if ok == 0 {
            return 1;
        }
        let path = String::from_utf16_lossy(&buf[..size as usize]);
        if file_name_of(&path).to_ascii_lowercase() == state.0 {
            state.1.push((pid, hwnd as usize));
        }
        1 // continue enumerating
    }

    /// All (pid, hwnd) pairs whose process image name matches
    /// `exe_file_name` (e.g. `"chrome.exe"`, case-insensitive).
    pub fn windows_for_exe(exe_file_name: &str) -> Vec<(u32, usize)> {
        let target = exe_file_name.to_ascii_lowercase();
        let mut state = (target, Vec::new());
        let ok = unsafe {
            EnumWindows(
                Some(enum_windows_proc),
                &mut state as *mut (String, Vec<(u32, usize)>) as isize,
            )
        };
        if ok == 0 {
            return Vec::new();
        }
        state.1
    }

    /// Gracefully close every top-level window of the named process
    /// (WM_CLOSE). Returns how many windows were messaged.
    pub fn close_windows_for_exe(exe_file_name: &str) -> usize {
        let mut count = 0;
        for (_pid, hwnd) in windows_for_exe(exe_file_name) {
            let hwnd = hwnd as HWND;
            if unsafe { IsWindow(hwnd) } != 0 && unsafe { PostMessageW(hwnd, WM_CLOSE, 0, 0) } != 0
            {
                count += 1;
            }
        }
        count
    }

    /// Force-terminate every process whose image name matches.
    /// Returns how many processes were terminated.
    pub fn terminate_processes_for_exe(exe_file_name: &str) -> usize {
        let target = exe_file_name.to_ascii_lowercase();
        let mut count = 0;
        let mut seen: Vec<u32> = Vec::new();
        for (pid, _hwnd) in windows_for_exe(exe_file_name) {
            if !seen.contains(&pid) {
                seen.push(pid);
            }
        }
        // Also catch windowless processes of the same image via snapshot.
        for pid in process_ids_for_exe(exe_file_name) {
            if !seen.contains(&pid) {
                seen.push(pid);
            }
        }
        for pid in seen {
            let handle = unsafe {
                OpenProcess(
                    PROCESS_TERMINATE | PROCESS_QUERY_LIMITED_INFORMATION,
                    0,
                    pid,
                )
            };
            if handle.is_null() || handle == INVALID_HANDLE_VALUE {
                continue;
            }
            // Re-verify identity before killing: the pid could in
            // principle have been recycled since enumeration.
            let mut buf = vec![0u16; 1024];
            let mut size = buf.len() as u32;
            let ok = unsafe { QueryFullProcessImageNameW(handle, 0, buf.as_mut_ptr(), &mut size) };
            let matches = ok != 0 && {
                let path = String::from_utf16_lossy(&buf[..size as usize]);
                file_name_of(&path).to_ascii_lowercase() == target
            };
            if matches && unsafe { TerminateProcess(handle, 1) } != 0 {
                count += 1;
            }
            unsafe {
                CloseHandle(handle);
            }
        }
        count
    }

    fn process_ids_for_exe(exe_file_name: &str) -> Vec<u32> {
        let target = exe_file_name.to_ascii_lowercase();
        let mut out = Vec::new();
        unsafe {
            let snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
            if snap.is_null() || snap == INVALID_HANDLE_VALUE {
                return out;
            }
            let mut entry: ProcessEntry32W = std::mem::zeroed();
            entry.dw_size = std::mem::size_of::<ProcessEntry32W>() as u32;
            if Process32FirstW(snap, &mut entry) != 0 {
                loop {
                    let raw = &entry.sz_exe_file;
                    let end = raw.iter().position(|&c| c == 0).unwrap_or(raw.len());
                    let name = String::from_utf16_lossy(&raw[..end]);
                    if name.to_ascii_lowercase() == target {
                        out.push(entry.th32_process_id);
                    }
                    if Process32NextW(snap, &mut entry) == 0 {
                        break;
                    }
                }
            }
            CloseHandle(snap);
        }
        out
    }

    /// Is any process with this image name running?
    pub fn app_running(exe_file_name: &str) -> bool {
        !process_ids_for_exe(exe_file_name).is_empty()
    }

    /// Show/minimize/maximize the foreground window.
    /// `command` is a ShowWindow command (SW_MINIMIZE=6, SW_MAXIMIZE=3,
    /// SW_RESTORE=9) passed by the executor.
    pub fn show_foreground_window(command: i32) -> Result<(), String> {
        let hwnd = unsafe { GetForegroundWindow() };
        if hwnd.is_null() {
            return Err("no foreground window".to_string());
        }
        let _ = command;
        match command {
            c if c == SW_MINIMIZE || c == SW_MAXIMIZE || c == SW_RESTORE => {
                unsafe {
                    ShowWindow(hwnd, command);
                }
                Ok(())
            }
            _ => Err(format!("unsupported window command {command}")),
        }
    }

    pub const SW_MINIMIZE: i32 = 6;
    pub const SW_MAXIMIZE: i32 = 3;
    pub const SW_RESTORE: i32 = 9;

    /// Send vertical mouse-wheel ticks via SendInput
    /// (positive = down, WHEEL_DELTA = 120 per click).
    pub fn send_wheel(clicks: i32) -> Result<(), String> {
        const MOUSEEVENTF_WHEEL: u32 = 0x0800;
        let input = Input {
            input_type: 0, // INPUT_MOUSE
            _pad: 0,
            union_: InputUnion {
                mi: MouseInput {
                    dx: 0,
                    dy: 0,
                    mouse_data: (clicks.wrapping_mul(120)) as u32,
                    dw_flags: MOUSEEVENTF_WHEEL,
                    time: 0,
                    _pad: 0,
                    dw_extra_info: 0,
                },
            },
        };
        let sent = unsafe { SendInput(1, &input, std::mem::size_of::<Input>() as i32) };
        if sent != 1 {
            Err(format!("SendInput(wheel) delivered {sent} of 1 events"))
        } else {
            Ok(())
        }
    }

    /// Send a key chord via SendInput: press all keys in order, then
    /// release them in reverse order. Virtual-key codes.
    pub fn send_chord(vks: &[u16]) -> Result<(), String> {
        if vks.is_empty() {
            return Ok(());
        }
        let mut inputs: Vec<Input> = Vec::with_capacity(vks.len() * 2);
        let mk = |vk: u16, flags: u32| Input {
            input_type: 1, // INPUT_KEYBOARD
            _pad: 0,
            union_: InputUnion {
                ki: KeyboardInput {
                    w_vk: vk,
                    w_scan: 0,
                    dw_flags: flags, // 0 = keydown, 2 = KEYEVENTF_KEYUP
                    time: 0,
                    _pad: 0,
                    dw_extra_info: 0,
                },
            },
        };
        for vk in vks {
            inputs.push(mk(*vk, 0));
        }
        for vk in vks.iter().rev() {
            inputs.push(mk(*vk, 0x0002));
        }
        let sent = unsafe {
            SendInput(
                inputs.len() as u32,
                inputs.as_ptr(),
                std::mem::size_of::<Input>() as i32,
            )
        };
        if sent as usize != inputs.len() {
            Err(format!(
                "SendInput delivered {sent} of {} events",
                inputs.len()
            ))
        } else {
            Ok(())
        }
    }

    // Keep `wide` referenced on all paths (used by tray-adjacent code
    // paths in some builds); avoid dead-code warnings.
    #[allow(dead_code)]
    fn _wide_ref() -> Vec<u16> {
        wide("x")
    }
}

#[cfg(windows)]
pub use imp::*;

/// Non-Windows stubs with identical signatures.
#[cfg(not(windows))]
mod stub {
    pub const SW_MINIMIZE: i32 = 6;
    pub const SW_MAXIMIZE: i32 = 3;
    pub const SW_RESTORE: i32 = 9;

    fn unsupported<T>() -> Result<T, String> {
        Err("Win32 helpers are only available on Windows".to_string())
    }

    pub fn launch_app(exe: &str, args: &[String]) -> Result<(), String> {
        // Launching itself is portable; window/process control is not.
        std::process::Command::new(exe)
            .args(args)
            .spawn()
            .map(|_| ())
            .map_err(|e| format!("failed to launch {exe}: {e}"))
    }

    pub fn windows_for_exe(_exe_file_name: &str) -> Vec<(u32, usize)> {
        Vec::new()
    }

    pub fn close_windows_for_exe(_exe_file_name: &str) -> usize {
        0
    }

    pub fn terminate_processes_for_exe(_exe_file_name: &str) -> usize {
        0
    }

    pub fn app_running(_exe_file_name: &str) -> bool {
        false
    }

    pub fn show_foreground_window(_command: i32) -> Result<(), String> {
        unsupported()
    }

    pub fn send_chord(_vks: &[u16]) -> Result<(), String> {
        unsupported()
    }

    pub fn send_wheel(_clicks: i32) -> Result<(), String> {
        unsupported()
    }
}

#[cfg(not(windows))]
pub use stub::*;
