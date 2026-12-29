use crate::checker::{AppCheckResult, CheckReport};
use crate::config::{self, default_cli_bin_dir};
use crate::manifest::{self, DEFAULT_TIMEOUT_MS};
use crate::registry;
use std::cell::RefCell;
use windows::core::PCWSTR;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Shell::{
    ShellExecuteW, Shell_NotifyIconW, NIF_ICON, NIF_INFO, NIF_MESSAGE, NIF_TIP, NIIF_INFO,
    NIM_ADD, NIM_DELETE, NIM_MODIFY, NOTIFYICONDATAW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyMenu, DestroyWindow,
    DispatchMessageW, GetCursorPos, GetMessageW, LoadIconW, PostQuitMessage, RegisterClassW,
    SetForegroundWindow, TrackPopupMenu, TranslateMessage, HWND_MESSAGE, IDI_APPLICATION,
    MF_GRAYED, MF_SEPARATOR, MF_STRING, MSG, SW_SHOWNORMAL, TPM_BOTTOMALIGN, TPM_LEFTALIGN,
    TPM_RIGHTBUTTON, WINDOW_EX_STYLE, WINDOW_STYLE, WM_COMMAND, WM_CONTEXTMENU, WM_DESTROY,
    WM_LBUTTONUP, WM_RBUTTONUP, WM_USER, WNDCLASSW,
};

const WM_TRAY_CALLBACK: u32 = WM_USER + 1;
const TRAY_ICON_ID: u32 = 1;
const ID_OPEN_HUB: usize = 999;
const ID_HEADER: usize = 1000;
const ID_APP_BASE: usize = 1100;
const ID_CHECK_AGAIN: usize = 2001;
const ID_EXIT: usize = 2002;

struct TrayState {
    report: CheckReport,
    manifest_source: String,
    nid: NOTIFYICONDATAW,
    icon_added: bool,
}

thread_local! {
    static TRAY_STATE: RefCell<Option<TrayState>> = const { RefCell::new(None) };
}

fn to_wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn copy_wide_trunc(dst: &mut [u16], text: &str) {
    dst.fill(0);
    if dst.is_empty() {
        return;
    }
    let max_units = dst.len() - 1;
    let mut i = 0;
    for unit in text.encode_utf16() {
        if i >= max_units {
            break;
        }
        dst[i] = unit;
        i += 1;
    }
    dst[i] = 0;
}

fn build_tooltip(report: &CheckReport) -> String {
    let n = report.updates_available;
    if n == 1 {
        "Kerkenez Installer — 1 update available".to_string()
    } else {
        format!("Kerkenez Installer — {n} updates available")
    }
}

fn build_balloon_body(report: &CheckReport) -> String {
    let outdated: Vec<&AppCheckResult> = report.outdated_apps().collect();
    let max_show = 4;
    let mut lines: Vec<String> = outdated
        .iter()
        .take(max_show)
        .map(|app| {
            let local = app.local_version.as_deref().unwrap_or("?");
            let remote = app.remote_version.as_deref().unwrap_or("?");
            format!("{}  {} → {}", app.name, local, remote)
        })
        .collect();
    if outdated.len() > max_show {
        lines.push(format!("...and {} more", outdated.len() - max_show));
    }
    lines.join("\n")
}

fn open_url(url: &str) {
    if !url.starts_with("https://") {
        return;
    }
    let verb = to_wide("open");
    let target = to_wide(url);
    unsafe {
        let _ = ShellExecuteW(
            None,
            PCWSTR(verb.as_ptr()),
            PCWSTR(target.as_ptr()),
            PCWSTR::null(),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        );
    }
}

fn update_icon(state: &mut TrayState, show_balloon: bool) {
    let tip = build_tooltip(&state.report);
    copy_wide_trunc(&mut state.nid.szTip, &tip);
    state.nid.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP;

    if show_balloon {
        let title = if state.report.updates_available == 1 {
            "Kerkenez Update Available"
        } else {
            "Kerkenez Updates Available"
        };
        let body = build_balloon_body(&state.report);
        copy_wide_trunc(&mut state.nid.szInfoTitle, title);
        copy_wide_trunc(&mut state.nid.szInfo, &body);
        state.nid.dwInfoFlags = NIIF_INFO;
        state.nid.uFlags |= NIF_INFO;
    }

    unsafe {
        if state.icon_added {
            let _ = Shell_NotifyIconW(NIM_MODIFY, &state.nid);
        } else {
            state.icon_added = Shell_NotifyIconW(NIM_ADD, &state.nid).as_bool();
        }
    }
}

fn remove_icon(state: &mut TrayState) {
    if state.icon_added {
        unsafe {
            let _ = Shell_NotifyIconW(NIM_DELETE, &state.nid);
        }
        state.icon_added = false;
    }
}

fn open_hub_ui() {
    if let Ok(exe) = std::env::current_exe() {
        let _ = std::process::Command::new(exe).spawn();
    }
}

fn show_context_menu(hwnd: HWND) {
    let items: Vec<(String, Option<String>)> = TRAY_STATE.with(|cell| {
        let guard = cell.borrow();
        match guard.as_ref() {
            Some(state) => state
                .report
                .outdated_apps()
                .map(|app| {
                    let local = app.local_version.as_deref().unwrap_or("?");
                    let remote = app.remote_version.as_deref().unwrap_or("?");
                    let label = format!("{}  {} → {}  (Open Release)", app.name, local, remote);
                    (label, app.release_url.clone())
                })
                .collect(),
            None => Vec::new(),
        }
    });

    unsafe {
        let Ok(menu) = CreatePopupMenu() else {
            return;
        };

        let open_w = to_wide("Open Kerkenez Installer");
        let _ = AppendMenuW(menu, MF_STRING, ID_OPEN_HUB, PCWSTR(open_w.as_ptr()));
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());

        let header = if items.len() == 1 {
            "1 Kerkenez update available".to_string()
        } else {
            format!("{} Kerkenez updates available", items.len())
        };
        let header_w = to_wide(&header);
        let _ = AppendMenuW(menu, MF_STRING | MF_GRAYED, ID_HEADER, PCWSTR(header_w.as_ptr()));
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());

        for (idx, (label, _)) in items.iter().enumerate() {
            let label_w = to_wide(label);
            let _ = AppendMenuW(menu, MF_STRING, ID_APP_BASE + idx, PCWSTR(label_w.as_ptr()));
        }

        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
        let check_w = to_wide("Check again");
        let exit_w = to_wide("Exit");
        let _ = AppendMenuW(menu, MF_STRING, ID_CHECK_AGAIN, PCWSTR(check_w.as_ptr()));
        let _ = AppendMenuW(menu, MF_STRING, ID_EXIT, PCWSTR(exit_w.as_ptr()));

        let mut pt = POINT::default();
        let _ = GetCursorPos(&mut pt);
        let _ = SetForegroundWindow(hwnd);
        let _ = TrackPopupMenu(
            menu,
            TPM_LEFTALIGN | TPM_BOTTOMALIGN | TPM_RIGHTBUTTON,
            pt.x,
            pt.y,
            Some(0),
            hwnd,
            None,
        );
        let _ = DestroyMenu(menu);
    }
}

fn handle_command(hwnd: HWND, cmd_id: usize) {
    if cmd_id == ID_OPEN_HUB {
        open_hub_ui();
        unsafe {
            let _ = DestroyWindow(hwnd);
        }
        return;
    }

    if cmd_id == ID_EXIT {
        unsafe {
            let _ = DestroyWindow(hwnd);
        }
        return;
    }

    if cmd_id == ID_CHECK_AGAIN {
        let manifest_src = TRAY_STATE.with(|cell| {
            cell.borrow()
                .as_ref()
                .map(|s| s.manifest_source.clone())
        });
        let Some(src) = manifest_src else {
            return;
        };

        let cfg = config::config_path()
            .map(|p| config::load_config(&p))
            .unwrap_or_default();
        let cli_dir = default_cli_bin_dir();

        if let Ok(m) = manifest::load_manifest(&src, DEFAULT_TIMEOUT_MS) {
            let installed = registry::scan_all_uninstall(Some("Kerkenez"));
            let report =
                crate::checker::evaluate_updates(&src, &m, &installed, &cfg, Some(&cli_dir));
            if report.updates_available == 0 {
                unsafe {
                    let _ = DestroyWindow(hwnd);
                }
                return;
            }
            TRAY_STATE.with(|cell| {
                if let Some(state) = cell.borrow_mut().as_mut() {
                    state.report = report;
                    update_icon(state, cfg.show_balloon);
                }
            });
        }
        return;
    }

    if cmd_id >= ID_APP_BASE {
        let idx = cmd_id - ID_APP_BASE;
        let url = TRAY_STATE.with(|cell| {
            cell.borrow()
                .as_ref()
                .and_then(|s| s.report.outdated_apps().nth(idx))
                .and_then(|app| app.release_url.clone())
        });
        if let Some(u) = url {
            open_url(&u);
        }
    }
}

unsafe extern "system" fn wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_TRAY_CALLBACK => {
            let event = (lparam.0 & 0xffff) as u32;
            if event == WM_LBUTTONUP {
                open_hub_ui();
                unsafe {
                    let _ = DestroyWindow(hwnd);
                }
                return LRESULT(0);
            }
            if event == WM_RBUTTONUP || event == WM_CONTEXTMENU {
                show_context_menu(hwnd);
                return LRESULT(0);
            }
            LRESULT(0)
        }
        WM_COMMAND => {
            let cmd_id = wparam.0 & 0xffff;
            handle_command(hwnd, cmd_id);
            LRESULT(0)
        }
        WM_DESTROY => {
            TRAY_STATE.with(|cell| {
                if let Some(mut state) = cell.borrow_mut().take() {
                    remove_icon(&mut state);
                }
            });
            unsafe { PostQuitMessage(0) };
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

/// Runs the pure-Win32 tray notification loop until the user exits or no updates remain.
/// Call this only when `initial_report.updates_available > 0`.
pub fn run_update_tray(initial_report: CheckReport, manifest_source: String, show_balloon: bool) {
    if initial_report.updates_available == 0 {
        return;
    }

    unsafe {
        let hinstance = GetModuleHandleW(None).unwrap_or_default();
        let class_name = to_wide("KerkenezInstallerTrayClass");
        let wc = WNDCLASSW {
            lpfnWndProc: Some(wnd_proc),
            hInstance: hinstance.into(),
            lpszClassName: PCWSTR(class_name.as_ptr()),
            ..Default::default()
        };
        let _ = RegisterClassW(&wc);

        let title = to_wide("Kerkenez Installer");
        let Ok(hwnd) = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            PCWSTR(class_name.as_ptr()),
            PCWSTR(title.as_ptr()),
            WINDOW_STYLE(0),
            0,
            0,
            0,
            0,
            Some(HWND_MESSAGE),
            None,
            Some(hinstance.into()),
            None,
        ) else {
            return;
        };

        let icon = LoadIconW(Some(hinstance.into()), PCWSTR(1 as *const u16))
            .or_else(|_| LoadIconW(None, IDI_APPLICATION))
            .unwrap_or_default();
        let mut nid = NOTIFYICONDATAW {
            cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: hwnd,
            uID: TRAY_ICON_ID,
            uFlags: NIF_MESSAGE | NIF_ICON | NIF_TIP,
            uCallbackMessage: WM_TRAY_CALLBACK,
            hIcon: icon,
            ..Default::default()
        };
        copy_wide_trunc(&mut nid.szTip, &build_tooltip(&initial_report));

        let mut state = TrayState {
            report: initial_report,
            manifest_source,
            nid,
            icon_added: false,
        };
        update_icon(&mut state, show_balloon);
        let added = state.icon_added;
        TRAY_STATE.with(|cell| {
            *cell.borrow_mut() = Some(state);
        });

        if !added {
            let _ = DestroyWindow(hwnd);
            return;
        }

        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }

        // Extra safety cleanup in case loop terminated without WM_DESTROY.
        TRAY_STATE.with(|cell| {
            if let Some(mut s) = cell.borrow_mut().take() {
                remove_icon(&mut s);
            }
        });
    }
}
