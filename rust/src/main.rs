// 鼠标电量 —— Windows 托盘鼠标电量显示（Rust 原生 Win32 版）
//
// 数据通道：
//   A) 蓝牙设备电量：进程内直接调 WinRT Windows.Devices.Power.Battery（零 PowerShell 子进程）。
//   B) YJX 2.4G 接收器：被动监听 vendor HID 输入流（AA 30 / F0 30 帧，电量 buf+8，充电 buf+9），
//      以及 A8A5 的 FF01:0010 通道每 8 分钟/鼠标唤醒后的单帧主动查询（WriteFile 中断 OUT）。
//      写入纪律：除这一帧外，不向任何设备写入任何字节；FF03 等未验证通道禁写。
//
// 托盘图标：圆环电量 + 居中数字；绿(>50)/黄(21-50)/红(<=20)；充电橙色闪电；无数据灰 "?"。
// 右键菜单：立即刷新 / 按需启动（计划任务）/ 说明 / 退出；<=20% 气泡提醒一次，充电或回升后重置。

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod bluetooth;
mod icon;

use std::collections::HashMap;
use std::ffi::c_void;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::os::windows::process::CommandExt;
use std::path::PathBuf;
use std::process::Command;
use std::sync::{mpsc, Mutex, MutexGuard, OnceLock};
use std::thread;
use std::time::{Duration, Instant};

use bluetooth::{query_bluetooth, BtDev};
use icon::make_icon;
use windows::core::{GUID, PCWSTR};
use windows::Win32::Devices::DeviceAndDriverInstallation::{
    CM_Get_Device_Interface_ListW, CM_Get_Device_Interface_List_SizeW, CM_GET_DEVICE_INTERFACE_LIST_PRESENT,
};
use windows::Win32::Devices::HumanInterfaceDevice::{
    HidD_FreePreparsedData, HidD_GetPreparsedData, HidP_GetCaps, HIDP_CAPS, HIDP_STATUS_SUCCESS,
    PHIDP_PREPARSED_DATA,
};
use windows::Win32::Foundation::*;
use windows::Win32::System::IO::CancelIoEx;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::SystemInformation::GetLocalTime;
use windows::Win32::System::Threading::{CreateEventW, CreateMutexW, SetEvent, WaitForSingleObject};
use windows::Win32::UI::HiDpi::{SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_SYSTEM_AWARE};
use windows::Win32::UI::Shell::{
    Shell_NotifyIconW, NIF_ICON, NIF_INFO, NIF_MESSAGE, NIF_TIP, NIIF_WARNING, NIM_ADD, NIM_DELETE,
    NIM_MODIFY, NOTIFYICONDATAW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyIcon, DestroyMenu,
    DestroyWindow, DispatchMessageW, GetCursorPos, GetMessageW, KillTimer, MessageBoxW, PostMessageW,
    PostQuitMessage, RegisterClassW, RegisterWindowMessageW, SetForegroundWindow, SetTimer,
    TrackPopupMenu, TranslateMessage, HICON, HMENU, MSG, TPM_NONOTIFY, TPM_RETURNCMD, TPM_RIGHTBUTTON,
    WINDOW_EX_STYLE, WNDCLASSW, WS_OVERLAPPED, MB_ICONINFORMATION, MB_OK, MF_CHECKED, MF_SEPARATOR,
    MF_STRING, WM_APP, WM_CLOSE, WM_CONTEXTMENU, WM_DESTROY, WM_NULL, WM_RBUTTONUP, WM_TIMER,
};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, ReadFile, WriteFile, FILE_FLAGS_AND_ATTRIBUTES, FILE_SHARE_READ, FILE_SHARE_WRITE,
    OPEN_EXISTING,
};

const MUTEX_NAME: &str = "ZCode_MouseBattery_Tray_SingleInstance";
const WINDOW_CLASS: &str = "MouseBatteryTray_Rust_Window";
const TASK_NAME: &str = "MouseBatteryTray";
const RUN_KEY_PATH: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
const RUN_VAL_NAME: &str = "MouseBatteryTray";
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

const WM_TRAY: u32 = WM_APP + 1;
const WM_APP_REDRAW: u32 = WM_APP + 2;
const TIMER_POLL: usize = 1;

const MENU_REFRESH: u32 = 1;
const MENU_AUTOSTART: u32 = 2;
const MENU_ABOUT: u32 = 3;
const MENU_EXIT: u32 = 4;

const LOW_THRESHOLD: i32 = 20;
const RECOVER_THRESHOLD: i32 = 25;

const DONGLE_PATTERNS: [&str; 3] = ["a8a5&pid_2255", "a8a4&pid_2255", "1ea7&pid_0066"];
const BAT_QUERY_FRAME: [u8; 9] = [0x30, 0xA5, 0x0B, 0x2E, 0x01, 0x01, 0x01, 0x00, 0x00];
const GUID_HID: GUID = GUID {
    data1: 0x4d1e55b2,
    data2: 0xf16f,
    data3: 0x11cf,
    data4: [0x88, 0xcb, 0x00, 0x11, 0x11, 0x00, 0x00, 0x30],
};

#[derive(Clone)]
struct VendorCol {
    path: String,
    usage_page: u16,
    in_len: u16,
    out_len: u16,
}

#[derive(Clone)]
struct Yjx {
    level: i32,
    charging: bool,
    updated: Instant,
}

struct Shared {
    yjx: HashMap<String, Yjx>,
    live_tags: Vec<String>,
    bt_devs: Vec<BtDev>,
    last_seen: Instant,
    ff01: Option<VendorCol>,
    last_query: Option<Instant>,
    low_warned: bool,
    autostart_on: bool,
    icon_raw: isize,
    tooltip: String,
    taskbar_msg: u32,
}

static GLOBAL: OnceLock<Mutex<Shared>> = OnceLock::new();
static WAKE_EVENT: OnceLock<isize> = OnceLock::new();
static LOG_PATH: OnceLock<PathBuf> = OnceLock::new();
static LOG_LOCK: Mutex<()> = Mutex::new(());

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn lock_shared() -> MutexGuard<'static, Shared> {
    GLOBAL
        .get()
        .expect("GLOBAL not initialized")
        .lock()
        .unwrap_or_else(|e| e.into_inner())
}

// ---------------- 日志 ----------------

fn log_path() -> &'static PathBuf {
    LOG_PATH.get_or_init(|| {
        let dir = std::env::current_exe()
            .ok()
            .and_then(|p| p.parent().map(|d| d.to_path_buf()))
            .unwrap_or_else(|| PathBuf::from("."));
        dir.join("鼠标电量.log")
    })
}

fn log(msg: &str) {
    let _g = LOG_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let path = log_path();
    if let Ok(md) = fs::metadata(path) {
        if md.len() > 1024 * 1024 {
            let old = path.with_file_name("鼠标电量.1.log");
            let _ = fs::remove_file(&old);
            let _ = fs::rename(path, &old);
        }
    }
    let st = unsafe { GetLocalTime() };
    let line = format!(
        "{:02}-{:02} {:02}:{:02}:{:02} {}\r\n",
        st.wMonth, st.wDay, st.wHour, st.wMinute, st.wSecond, msg
    );
    if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(path) {
        let _ = f.write_all(line.as_bytes());
    }
}

fn err_code(e: &windows::core::Error) -> u32 {
    let raw = e.code().0 as u32;
    let low = raw & 0xFFFF;
    if low != 0 {
        low
    } else {
        raw
    }
}

// ---------------- 隐藏子进程（schtasks / reg，仅开机与用户点菜单时） ----------------

fn run_hidden(program: &str, args: &[&str]) -> std::io::Result<std::process::Output> {
    Command::new(program).args(args).creation_flags(CREATE_NO_WINDOW).output()
}

fn is_autostart_on() -> bool {
    run_hidden("schtasks", &["/query", "/tn", TASK_NAME])
        .map(|o| o.status.success())
        .unwrap_or(false)
}

fn xml_esc(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

fn set_autostart(on: bool) -> bool {
    // 迁移回收：旧版 HKCU Run 自启项不再使用，直接清掉
    let _ = run_hidden(
        "reg",
        &["delete", RUN_KEY_PATH, "/v", RUN_VAL_NAME, "/f"],
    );

    let exe = std::env::current_exe()
        .map(|p| p.to_string_lossy().to_string())
        .unwrap_or_default();
    let dir = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.to_string_lossy().to_string()))
        .unwrap_or_default();

    if on {
        let sub = "&lt;QueryList&gt;&lt;Query Id=\"0\" Path=\"Microsoft-Windows-Kernel-PnP/Configuration\"&gt;\
&lt;Select Path=\"Microsoft-Windows-Kernel-PnP/Configuration\"&gt;\
*[System[Provider[@Name='Microsoft-Windows-Kernel-PnP'] and (EventID=410)]]\
&lt;/Select&gt;&lt;/Query&gt;&lt;/QueryList&gt;";
        let body = format!(
            "<?xml version=\"1.0\" encoding=\"UTF-16\"?>\
<Task version=\"1.2\" xmlns=\"http://schemas.microsoft.com/windows/2004/02/mit/task\">\
<Triggers><EventTrigger><Enabled>true</Enabled><Subscription>{}</Subscription>\
<Delay>PT3S</Delay></EventTrigger></Triggers>\
<Settings><MultipleInstancesPolicy>IgnoreNew</MultipleInstancesPolicy>\
<DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries>\
<StopIfGoingOnBatteries>false</StopIfGoingOnBatteries>\
<ExecutionTimeLimit>PT0S</ExecutionTimeLimit>\
<StartWhenAvailable>true</StartWhenAvailable></Settings>\
<Actions Context=\"Author\"><Exec><Command>{}</Command>\
<WorkingDirectory>{}</WorkingDirectory></Exec></Actions></Task>",
            sub,
            xml_esc(&exe),
            xml_esc(&dir)
        );
        let xml_path = std::env::temp_dir().join(format!("{}.xml", TASK_NAME));
        let mut bytes = Vec::with_capacity(2 + body.len() * 2);
        bytes.extend_from_slice(&[0xFF, 0xFE]);
        for u in body.encode_utf16() {
            bytes.extend_from_slice(&u.to_le_bytes());
        }
        if let Err(e) = fs::write(&xml_path, &bytes) {
            log(&format!("计划任务注册异常: {e}"));
            return false;
        }
        let xml_str = xml_path.to_string_lossy().to_string();
        match run_hidden("schtasks", &["/create", "/tn", TASK_NAME, "/xml", &xml_str, "/f"]) {
            Ok(o) => {
                let ok = o.status.success();
                if ok {
                    log(&format!("计划任务注册({}): OK", TASK_NAME));
                } else {
                    let mut out = String::from_utf8_lossy(&o.stdout).to_string();
                    if !o.stderr.is_empty() {
                        out.push_str(&String::from_utf8_lossy(&o.stderr));
                    }
                    log(&format!("计划任务注册({}): 失败，输出: {}", TASK_NAME, out.trim()));
                }
                ok
            }
            Err(e) => {
                log(&format!("计划任务注册异常: {e}"));
                false
            }
        }
    } else {
        let _ = run_hidden("schtasks", &["/delete", "/tn", TASK_NAME, "/f"]);
        log(&format!("计划任务注销({})完成", TASK_NAME));
        true
    }
}

// ---------------- HID 枚举与 2.4G 监听/查询 ----------------

unsafe fn try_caps(path: &str) -> Option<(u16, u16, u16)> {
    let w = wide(path);
    let h = CreateFileW(
        PCWSTR(w.as_ptr()),
        0,
        FILE_SHARE_READ | FILE_SHARE_WRITE,
        None,
        OPEN_EXISTING,
        FILE_FLAGS_AND_ATTRIBUTES(0),
        None,
    )
    .ok()?;
    let mut prep = PHIDP_PREPARSED_DATA(0);
    let mut result = None;
    if HidD_GetPreparsedData(h, &mut prep) {
        let mut caps = HIDP_CAPS::default();
        if HidP_GetCaps(prep, &mut caps) == HIDP_STATUS_SUCCESS {
            result = Some((caps.UsagePage, caps.InputReportByteLength, caps.OutputReportByteLength));
        }
        let _ = HidD_FreePreparsedData(prep);
    }
    let _ = CloseHandle(h);
    result
}

fn enumerate_vendor_cols(filter: &str) -> Vec<VendorCol> {
    let mut result = Vec::new();
    let mut len: u32 = 0;
    let cr = unsafe {
        CM_Get_Device_Interface_List_SizeW(
            &mut len,
            &GUID_HID,
            PCWSTR::null(),
            CM_GET_DEVICE_INTERFACE_LIST_PRESENT,
        )
    };
    if cr.0 != 0 || len < 2 {
        return result;
    }
    let mut buf = vec![0u16; len as usize];
    let cr = unsafe {
        CM_Get_Device_Interface_ListW(
            &GUID_HID,
            PCWSTR::null(),
            &mut buf,
            CM_GET_DEVICE_INTERFACE_LIST_PRESENT,
        )
    };
    if cr.0 != 0 {
        return result;
    }
    let filter_low = filter.to_lowercase();
    let mut cur = String::new();
    for i in 0..len as usize {
        let ch = buf[i];
        if ch == 0 {
            if !cur.is_empty() && cur.to_lowercase().contains(&filter_low) {
                if let Some((page, in_len, out_len)) = unsafe { try_caps(&cur) } {
                    if page >= 0xFF00 && in_len > 0 {
                        result.push(VendorCol {
                            path: cur.clone(),
                            usage_page: page,
                            in_len,
                            out_len,
                        });
                    }
                }
            }
            cur.clear();
            if i + 1 < len as usize && buf[i + 1] == 0 {
                break;
            }
        } else if let Some(c) = char::from_u32(ch as u32) {
            cur.push(c);
        }
    }
    result
}

fn any_dongle_present() -> bool {
    DONGLE_PATTERNS
        .iter()
        .any(|p| !enumerate_vendor_cols(p).is_empty())
}

struct HandleGuard(HANDLE);
impl Drop for HandleGuard {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

fn wake_event_handle() -> Option<HANDLE> {
    WAKE_EVENT
        .get()
        .map(|raw| HANDLE(*raw as *mut c_void))
}

fn post_redraw(hwnd_raw: isize) {
    unsafe {
        let _ = PostMessageW(
            Some(HWND(hwnd_raw as *mut c_void)),
            WM_APP_REDRAW,
            WPARAM(0),
            LPARAM(0),
        );
    }
}

fn find_header(buf: &[u8]) -> Option<usize> {
    for i in 0..=1usize {
        if i + 1 < buf.len() {
            let pair = (buf[i], buf[i + 1]);
            if pair == (0xAA, 0x30) || pair == (0xF0, 0x30) {
                return Some(i);
            }
        }
    }
    None
}

fn parse_battery_frame(tag: &str, page: u16, buf: &[u8], hdr: usize, hwnd_raw: isize) {
    if hdr + 9 >= buf.len() {
        return;
    }
    let level = buf[hdr + 8] as i32;
    let charging = buf[hdr + 9] != 0;
    let echo_zero = buf[hdr + 2..=hdr + 7].iter().all(|&b| b == 0);
    if level > 100 {
        return; // 不画假数据
    }
    if echo_zero && level == 0 {
        return; // 全零载荷 = 休眠占位帧，不采信
    }
    {
        let mut g = lock_shared();
        let entry = g.yjx.entry(tag.to_string()).or_insert_with(|| Yjx {
            level: -1,
            charging: false,
            updated: Instant::now(),
        });
        entry.level = level;
        entry.charging = charging;
        entry.updated = Instant::now();
    }
    log(&format!("YJX {} page {:04X}: {}% 充电={}", tag, page, level, charging));
    post_redraw(hwnd_raw);
}

fn dump_unknown(tag: &str, page: u16, buf: &[u8]) {
    if buf.len() < 2 {
        return;
    }
    let check = buf.len().min(8);
    if buf[..check].iter().all(|&b| b == 0) {
        return;
    }
    let m = buf.len().min(16);
    let mut hex = String::new();
    for b in &buf[..m] {
        hex.push_str(&format!("{:02x} ", b));
    }
    log(&format!("YJX {} page {:04X} 未知帧: {}", tag, page, hex));
}

fn col_reader(tag: String, vc: VendorCol, hwnd_raw: isize) {
    let w = wide(&vc.path);
    let h = match unsafe {
        CreateFileW(
            PCWSTR(w.as_ptr()),
            GENERIC_READ.0,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            None,
            OPEN_EXISTING,
            FILE_FLAGS_AND_ATTRIBUTES(0),
            None,
        )
    } {
        Ok(h) => h,
        Err(_) => return,
    };
    let _guard = HandleGuard(h);
    let mut buf = vec![0u8; (vc.in_len as usize).max(1)];
    loop {
        let mut n: u32 = 0;
        match unsafe { ReadFile(h, Some(&mut buf), Some(&mut n), None) } {
            Ok(()) => {}
            Err(_) => break,
        }
        let n = n as usize;
        if n == 0 {
            continue;
        }
        if vc.usage_page == 0xFF01 && buf[0] == 0xF0 && n > 1 && buf[1] != 0x30 {
            if let Some(ev) = wake_event_handle() {
                unsafe {
                    let _ = SetEvent(ev);
                }
            }
        }
        let data = &buf[..n];
        if let Some(hdr) = find_header(data) {
            parse_battery_frame(&tag, vc.usage_page, data, hdr, hwnd_raw);
        } else {
            dump_unknown(&tag, vc.usage_page, data);
        }
    }
}

fn listener_loop(tag: String, cols: Vec<VendorCol>, hwnd_raw: isize) {
    let mut handles = Vec::new();
    for vc in cols {
        let t = tag.clone();
        handles.push(thread::spawn(move || col_reader(t, vc, hwnd_raw)));
    }
    for h in handles {
        let _ = h.join();
    }
    {
        let mut g = lock_shared();
        g.live_tags.retain(|t| t != &tag);
        if tag == "A8A5" {
            g.ff01 = None;
        }
    }
    log(&format!("监听退出: {}", tag));
}

fn ensure_yjx_listeners(hwnd_raw: isize) {
    for pattern in DONGLE_PATTERNS {
        let tag = pattern[..4].to_ascii_uppercase();
        let need = {
            let g = lock_shared();
            !g.live_tags.iter().any(|t| t == &tag)
        };
        if !need {
            continue;
        }
        let cols = enumerate_vendor_cols(pattern);
        if cols.is_empty() {
            continue;
        }
        let mut start = false;
        {
            let mut g = lock_shared();
            if !g.live_tags.iter().any(|t| t == &tag) {
                g.live_tags.push(tag.clone());
                if tag == "A8A5" && g.ff01.is_none() {
                    for vc in &cols {
                        if vc.usage_page == 0xFF01 && vc.out_len >= 64 {
                            g.ff01 = Some(vc.clone());
                            break;
                        }
                    }
                }
                start = true;
            }
        }
        if start {
            log(&format!("监听启动: {} ({} 个 vendor 集合)", tag, cols.len()));
            let t = tag.clone();
            thread::spawn(move || listener_loop(t, cols, hwnd_raw));
        }
    }
}

fn query_once(vc: &VendorCol, by_event: bool) {
    let mode = if by_event { "事件触发" } else { "周期" };
    let w = wide(&vc.path);
    let h = match unsafe {
        CreateFileW(
            PCWSTR(w.as_ptr()),
            GENERIC_WRITE.0,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            None,
            OPEN_EXISTING,
            FILE_FLAGS_AND_ATTRIBUTES(0),
            None,
        )
    } {
        Ok(h) => h,
        Err(e) => {
            log(&format!("2.4G 查询: FF01 打开失败 err {}", err_code(&e)));
            return;
        }
    };
    let _guard = HandleGuard(h);
    let total_len = vc.out_len as usize;
    if total_len < 1 + BAT_QUERY_FRAME.len() {
        return;
    }
    let mut wire = vec![0u8; total_len];
    wire[0] = 0xF0;
    wire[1..1 + BAT_QUERY_FRAME.len()].copy_from_slice(&BAT_QUERY_FRAME);

    let (tx, rx) = mpsc::channel::<(bool, u32, u32)>();
    let raw = h.0 as isize;
    let total = wire.len() as u32;
    thread::spawn(move || {
        let hh = HANDLE(raw as *mut c_void);
        let mut written: u32 = 0;
        let res = unsafe { WriteFile(hh, Some(&wire), Some(&mut written), None) };
        let (ok, err) = match res {
            Ok(()) => (true, 0u32),
            Err(e) => (false, err_code(&e)),
        };
        let _ = tx.send((ok, written, err));
    });

    match rx.recv_timeout(Duration::from_secs(12)) {
        Ok((ok, written, err)) => {
            if ok {
                log(&format!("2.4G 查询({}): WriteFile OK({}/{})，等回包", mode, written, total));
            } else {
                log(&format!("2.4G 查询({}): WriteFile err {}", mode, err));
            }
        }
        Err(_) => {
            unsafe {
                let _ = CancelIoEx(h, None);
            }
            let _ = rx.recv_timeout(Duration::from_millis(300));
            unsafe {
                let _ = CancelIoEx(h, None);
            }
            log(&format!(
                "2.4G 查询({}): 接收器 12s 未完成（鼠标睡着）——帧已发，等回包",
                mode
            ));
        }
    }
}

fn query_loop() {
    loop {
        let signaled = match wake_event_handle() {
            Some(ev) => unsafe { WaitForSingleObject(ev, 1000) == WAIT_OBJECT_0 },
            None => {
                thread::sleep(Duration::from_secs(1));
                false
            }
        };
        let vc = {
            let g = lock_shared();
            g.ff01.clone()
        };
        let vc = match vc {
            Some(v) => v,
            None => continue,
        };
        let now = Instant::now();
        let wake_and_periodic = {
            let mut g = lock_shared();
            let wake = signaled
                && g
                    .last_query
                    .map_or(true, |t| now.duration_since(t) >= Duration::from_secs(3));
            let periodic = g
                .last_query
                .map_or(true, |t| now.duration_since(t) >= Duration::from_secs(8 * 60));
            if !wake && !periodic {
                (false, false)
            } else {
                g.last_query = Some(now);
                (wake, true)
            }
        };
        if wake_and_periodic.1 {
            query_once(&vc, wake_and_periodic.0);
        }
    }
}

// ---------------- 蓝牙刷新 ----------------

fn refresh_bluetooth(hwnd_raw: isize) {
    thread::spawn(move || {
        match query_bluetooth() {
            Ok(list) => {
                {
                    let mut g = lock_shared();
                    g.bt_devs = list;
                }
                post_redraw(hwnd_raw);
            }
            Err(e) => {
                log(&format!("蓝牙电量读取失败: {}", e));
                post_redraw(hwnd_raw);
            }
        }
    });
}

// ---------------- 托盘图标 / tooltip / 低电量 ----------------

fn base_nid(hwnd: HWND, icon_raw: isize, tip: &str) -> NOTIFYICONDATAW {
    let mut nid: NOTIFYICONDATAW = unsafe { std::mem::zeroed() };
    nid.cbSize = std::mem::size_of::<NOTIFYICONDATAW>() as u32;
    nid.hWnd = hwnd;
    nid.uID = 1;
    nid.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP;
    nid.uCallbackMessage = WM_TRAY;
    nid.hIcon = HICON(icon_raw as *mut c_void);
    copy_to_buf(&mut nid.szTip, tip);
    nid
}

fn copy_to_buf(dst: &mut [u16], s: &str) {
    let units: Vec<u16> = s.encode_utf16().collect();
    let n = units.len().min(dst.len().saturating_sub(1));
    dst[..n].copy_from_slice(&units[..n]);
    if n < dst.len() {
        dst[n] = 0;
    }
}

fn is_mouse_name(name: &str) -> bool {
    if name.is_empty() {
        return false;
    }
    let low = name.to_lowercase();
    low.contains("mouse") || low.contains("鼠标") || low.contains("acer")
}

fn build_tooltip(
    mouse_bt: &Option<BtDev>,
    others: &[BtDev],
    yjx_fresh: Option<(i32, bool)>,
) -> String {
    let mut sb = String::new();
    if let Some((level, charging)) = yjx_fresh {
        sb.push_str(&format!(
            "鼠标(2.4G接收器) {}%{}",
            level,
            if charging { " 充电中" } else { "" }
        ));
    } else if let Some(m) = mouse_bt {
        sb.push_str(&format!(
            "{} {}%{}",
            m.name,
            m.level,
            if m.charging { " 充电中" } else { "" }
        ));
    }
    for d in others {
        if !sb.is_empty() {
            sb.push_str(" | ");
        }
        sb.push_str(&format!("{} {}%", d.name, d.level));
    }
    if sb.is_empty() {
        return "未发现电量数据；宏碁鼠标切蓝牙模式即可原生显示（2.4G 模式等待重连上报）".to_string();
    }
    if sb.chars().count() > 120 {
        let cut: String = sb.chars().take(117).collect();
        format!("{}...", cut)
    } else {
        sb
    }
}

fn replace_tray_icon(hwnd: HWND, new_icon: HICON, tooltip: &str) {
    let old_raw = {
        let g = lock_shared();
        g.icon_raw
    };
    let new_raw = new_icon.0 as isize;
    let mut nid = base_nid(hwnd, new_raw, tooltip);
    nid.uFlags = NIF_ICON | NIF_TIP;
    let ok = unsafe { Shell_NotifyIconW(NIM_MODIFY, &nid).as_bool() };
    if ok {
        {
            let mut g = lock_shared();
            g.icon_raw = new_raw;
            g.tooltip = tooltip.to_string();
        }
        if old_raw != 0 && old_raw != new_raw {
            unsafe {
                let _ = DestroyIcon(HICON(old_raw as *mut c_void));
            }
        }
    } else {
        unsafe {
            let _ = DestroyIcon(new_icon);
        }
        log("更新托盘图标失败");
    }
}

fn show_balloon(hwnd: HWND, title: &str, text: &str) {
    let (icon_raw, tip) = {
        let g = lock_shared();
        (g.icon_raw, g.tooltip.clone())
    };
    let mut nid = base_nid(hwnd, icon_raw, &tip);
    nid.uFlags = NIF_INFO;
    copy_to_buf(&mut nid.szInfoTitle, title);
    copy_to_buf(&mut nid.szInfo, text);
    nid.dwInfoFlags = NIIF_WARNING;
    nid.Anonymous.uTimeout = 8000;
    unsafe {
        let _ = Shell_NotifyIconW(NIM_MODIFY, &nid);
    }
}

fn low_battery_check(hwnd: HWND, level: Option<i32>, charging: bool) {
    let level = match level {
        Some(v) => v,
        None => return,
    };
    if charging || level > RECOVER_THRESHOLD {
        let mut g = lock_shared();
        g.low_warned = false;
        return;
    }
    let should_warn = {
        let mut g = lock_shared();
        if level <= LOW_THRESHOLD && !g.low_warned {
            g.low_warned = true;
            true
        } else {
            false
        }
    };
    if should_warn {
        show_balloon(hwnd, "鼠标电量低", &format!("鼠标电量约 {}%，建议充电。", level));
    }
}

fn do_redraw(hwnd: HWND) {
    let (yjx_fresh, bt_devs) = {
        let g = lock_shared();
        let now = Instant::now();
        let mut fresh = None;
        if let Some(y) = g.yjx.get("A8A5") {
            if now.duration_since(y.updated) < Duration::from_secs(10 * 60) {
                fresh = Some((y.level, y.charging));
            }
        }
        if fresh.is_none() {
            for y in g.yjx.values() {
                if now.duration_since(y.updated) < Duration::from_secs(10 * 60) {
                    fresh = Some((y.level, y.charging));
                    break;
                }
            }
        }
        (fresh, g.bt_devs.clone())
    };

    let mut mouse_bt: Option<BtDev> = None;
    let mut others: Vec<BtDev> = Vec::new();
    for d in bt_devs {
        if mouse_bt.is_none() && is_mouse_name(&d.name) {
            mouse_bt = Some(d);
        } else {
            others.push(d);
        }
    }

    // 显示优先级：2.4G 实测帧 > 蓝牙鼠标 > 蓝牙其他设备
    let (level, charging) = if let Some((lv, ch)) = yjx_fresh {
        (Some(lv), ch)
    } else if let Some(ref m) = mouse_bt {
        (Some(m.level), m.charging)
    } else if let Some(first) = others.first() {
        (Some(first.level), first.charging)
    } else {
        (None, false)
    };

    let tooltip = build_tooltip(&mouse_bt, &others, yjx_fresh);
    if let Some(new_icon) = make_icon(level, charging) {
        replace_tray_icon(hwnd, new_icon, &tooltip);
    }
    low_battery_check(hwnd, level, charging);
}

// ---------------- 按需启动 / 轮询 / 自动退出 ----------------

fn poll_all_ui(hwnd: HWND) {
    refresh_bluetooth(hwnd.0 as isize);
    ensure_yjx_listeners(hwnd.0 as isize);
    do_redraw(hwnd);
}

fn check_auto_exit(hwnd: HWND) {
    let (alive, last_seen) = {
        let g = lock_shared();
        (!g.live_tags.is_empty() || !g.bt_devs.is_empty(), g.last_seen)
    };
    if alive {
        lock_shared().last_seen = Instant::now();
        return;
    }
    if last_seen.elapsed() >= Duration::from_secs(5 * 60) {
        log("5 分钟确认期内未见任何相关设备，按需启动策略退出（设备回来时计划任务会重新拉起）");
        clean_exit(hwnd);
    }
}

fn clean_exit(hwnd: HWND) {
    unsafe {
        let _ = KillTimer(Some(hwnd), TIMER_POLL);
    }
    let (icon_raw, tip) = {
        let mut g = lock_shared();
        let r = (g.icon_raw, g.tooltip.clone());
        g.icon_raw = 0;
        r
    };
    let nid = base_nid(
        hwnd,
        icon_raw,
        &tip,
    );
    unsafe {
        let _ = Shell_NotifyIconW(NIM_DELETE, &nid);
        if icon_raw != 0 {
            let _ = DestroyIcon(HICON(icon_raw as *mut c_void));
        }
        let _ = DestroyWindow(hwnd);
    }
}

// ---------------- 托盘菜单 / 说明 ----------------

fn show_about(hwnd: HWND) {
    let text = "宏碁鼠标切到蓝牙模式后，本程序经系统原生接口读取其电量（设置-蓝牙和其他设备里能看到的，这里也能看到）。\n\
「按需启动」打开后，由计划任务在接收器插入/开机时自动拉起本程序，平时不驻留；\n\
所有相关设备（接收器+蓝牙电量设备）消失 5 分钟后自动退出，设备回来时再被拉起。\n\
回收策略：日志超 1MB 自动滚动（只留一份旧档），退出时句柄/线程/图标统一清理。\n\
2.4G 接收器模式有两条路：被动监听（鼠标开机/重连时接收器主动吐帧）+ 主动查询（每 8 分钟或鼠标刚唤醒时，\n\
向接收器发一次官方网页驱动同款电量查询单帧——acer-OMR221 网页驱动 s2i21.yjx2012.com 原协议）。\n\
除这一帧外本程序不向任何设备写入任何字节。";
    let text_w = wide(text);
    let cap_w = wide("鼠标电量 说明");
    unsafe {
        let _ = MessageBoxW(
            Some(hwnd),
            PCWSTR(text_w.as_ptr()),
            PCWSTR(cap_w.as_ptr()),
            MB_OK | MB_ICONINFORMATION,
        );
    }
}

fn show_tray_menu(hwnd: HWND) {
    unsafe {
        let menu: HMENU = match CreatePopupMenu() {
            Ok(m) => m,
            Err(_) => return,
        };
        let auto_on = {
            let g = lock_shared();
            g.autostart_on
        };
        let w_refresh = wide("立即刷新");
        let w_auto = wide("按需启动（检测到鼠标才运行）");
        let w_about = wide("说明");
        let w_exit = wide("退出");

        let _ = AppendMenuW(menu, MF_STRING, MENU_REFRESH as usize, PCWSTR(w_refresh.as_ptr()));
        let auto_flags = if auto_on {
            MF_STRING | MF_CHECKED
        } else {
            MF_STRING
        };
        let _ = AppendMenuW(menu, auto_flags, MENU_AUTOSTART as usize, PCWSTR(w_auto.as_ptr()));
        let _ = AppendMenuW(menu, MF_STRING, MENU_ABOUT as usize, PCWSTR(w_about.as_ptr()));
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
        let _ = AppendMenuW(menu, MF_STRING, MENU_EXIT as usize, PCWSTR(w_exit.as_ptr()));

        let mut pt = POINT { x: 0, y: 0 };
        let _ = GetCursorPos(&mut pt);
        let _ = SetForegroundWindow(hwnd);
        let cmd = TrackPopupMenu(
            menu,
            TPM_RIGHTBUTTON | TPM_RETURNCMD | TPM_NONOTIFY,
            pt.x,
            pt.y,
            None,
            hwnd,
            None,
        );
        let _ = PostMessageW(Some(hwnd), WM_NULL, WPARAM(0), LPARAM(0));
        let _ = DestroyMenu(menu);

        match cmd.0 as u32 {
            MENU_REFRESH => poll_all_ui(hwnd),
            MENU_AUTOSTART => {
                let target = !auto_on;
                let _ = set_autostart(target);
                let actual = is_autostart_on();
                lock_shared().autostart_on = actual;
            }
            MENU_ABOUT => show_about(hwnd),
            MENU_EXIT => clean_exit(hwnd),
            _ => {}
        }
    }
}

fn readd_tray(hwnd: HWND) {
    let (icon_raw, tip) = {
        let g = lock_shared();
        (g.icon_raw, g.tooltip.clone())
    };
    let mut nid = base_nid(hwnd, icon_raw, &tip);
    nid.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP;
    unsafe {
        let _ = Shell_NotifyIconW(NIM_ADD, &nid);
    }
}

// ---------------- 窗口过程与主流程 ----------------

unsafe extern "system" fn wnd_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match msg {
        WM_TRAY => {
            let ev = (lparam.0 as u32) & 0xFFFF;
            if ev == WM_RBUTTONUP || ev == WM_CONTEXTMENU {
                show_tray_menu(hwnd);
            }
            return LRESULT(0);
        }
        WM_APP_REDRAW => {
            do_redraw(hwnd);
            return LRESULT(0);
        }
        WM_TIMER if wparam.0 == TIMER_POLL => {
            poll_all_ui(hwnd);
            check_auto_exit(hwnd);
            return LRESULT(0);
        }
        WM_CLOSE => {
            clean_exit(hwnd);
            return LRESULT(0);
        }
        WM_DESTROY => {
            PostQuitMessage(0);
            return LRESULT(0);
        }
        _ => {}
    }
    if let Some(lock) = GLOBAL.get() {
        let taskbar_msg = {
            let g = lock.lock().unwrap_or_else(|e| e.into_inner());
            g.taskbar_msg
        };
        if taskbar_msg != 0 && msg == taskbar_msg {
            readd_tray(hwnd);
            return LRESULT(0);
        }
    }
    DefWindowProcW(hwnd, msg, wparam, lparam)
}

fn run_app() {
    let wake_raw = match unsafe { CreateEventW(None, false, false, PCWSTR::null()) } {
        Ok(h) => h.0 as isize,
        Err(e) => {
            log(&format!("创建唤醒事件失败: {e}"));
            return;
        }
    };
    let _ = WAKE_EVENT.set(wake_raw);

    let hmod = match unsafe { GetModuleHandleW(PCWSTR::null()) } {
        Ok(h) => h,
        Err(e) => {
            log(&format!("获取模块句柄失败: {e}"));
            return;
        }
    };
    let class_w = wide(WINDOW_CLASS);
    let mut wc: WNDCLASSW = unsafe { std::mem::zeroed() };
    wc.lpfnWndProc = Some(wnd_proc);
    wc.hInstance = HINSTANCE(hmod.0);
    wc.lpszClassName = PCWSTR(class_w.as_ptr());
    if unsafe { RegisterClassW(&wc) } == 0 {
        log(&format!("窗口类注册失败 err {}", unsafe { GetLastError().0 }));
        return;
    }

    let title_w = wide("MouseBatteryTray");
    let hwnd = match unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE(0),
            PCWSTR(class_w.as_ptr()),
            PCWSTR(title_w.as_ptr()),
            WS_OVERLAPPED,
            0,
            0,
            0,
            0,
            None,
            None,
            Some(HINSTANCE(hmod.0)),
            None,
        )
    } {
        Ok(h) => h,
        Err(e) => {
            log(&format!("创建窗口失败: {e}"));
            return;
        }
    };

    let taskbar_w = wide("TaskbarCreated");
    let taskbar_msg = unsafe { RegisterWindowMessageW(PCWSTR(taskbar_w.as_ptr())) };

    let initial_icon = match make_icon(None, false) {
        Some(i) => i,
        None => {
            log("托盘图标创建失败");
            return;
        }
    };
    let autostart_on = is_autostart_on();
    let initial_tip = "鼠标电量启动中…";

    let shared = Shared {
        yjx: HashMap::new(),
        live_tags: Vec::new(),
        bt_devs: Vec::new(),
        last_seen: Instant::now(),
        ff01: None,
        last_query: None,
        low_warned: false,
        autostart_on,
        icon_raw: initial_icon.0 as isize,
        tooltip: initial_tip.to_string(),
        taskbar_msg,
    };
    let _ = GLOBAL.set(Mutex::new(shared));

    let mut nid = base_nid(hwnd, initial_icon.0 as isize, initial_tip);
    nid.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP;
    if !unsafe { Shell_NotifyIconW(NIM_ADD, &nid).as_bool() } {
        log("托盘图标添加失败");
        return;
    }

    poll_all_ui(hwnd);
    let _ = thread::spawn(query_loop);
    unsafe {
        let tid = SetTimer(Some(hwnd), TIMER_POLL, 5 * 60 * 1000, None);
        if tid == 0 {
            log("定时器创建失败");
        }
    }

    let mut msg: MSG = unsafe { std::mem::zeroed() };
    loop {
        let r = unsafe { GetMessageW(&mut msg, None, 0, 0) };
        if r.0 <= 0 {
            break;
        }
        unsafe {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}

fn main() {
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_SYSTEM_AWARE);
    }

    let mw = wide(MUTEX_NAME);
    let _mutex = unsafe {
        SetLastError(WIN32_ERROR(0));
        match CreateMutexW(None, true, PCWSTR(mw.as_ptr())) {
            Ok(h) => {
                if GetLastError() == ERROR_ALREADY_EXISTS {
                    return;
                }
                h
            }
            Err(_) => return,
        }
    };

    if !any_dongle_present() {
        log("启动即退: 未发现相关接收器（按需启动策略）");
        return;
    }

    run_app();
}