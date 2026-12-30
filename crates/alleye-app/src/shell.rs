use std::ffi::c_void;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::process::CommandExt;
use std::process::Command;
use std::ptr;

use windows_sys::core::GUID;
use windows_sys::Win32::Foundation::{HWND, SIZE};
use windows_sys::Win32::Graphics::Gdi::HBITMAP;
use windows_sys::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData,
};
use windows_sys::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE};

#[link(name = "kernel32")]
extern "system" {
    fn GlobalFree(hmem: *mut c_void) -> *mut c_void;
}
use windows_sys::Win32::UI::WindowsAndMessaging::{HICON, MB_ICONINFORMATION, MB_OK, MessageBoxW, SW_SHOWNORMAL};

pub const WM_APP_TRAY: u32 = 0x8000 + 3;
const TRAY_ICON_ID: u32 = 1;
const NIM_ADD: u32 = 0x0000_0000;
const NIM_DELETE: u32 = 0x0000_0002;
const NIF_MESSAGE: u32 = 0x0000_0001;
const NIF_ICON: u32 = 0x0000_0002;
const NIF_TIP: u32 = 0x0000_0004;

const HKEY_CURRENT_USER: isize = 0x8000_0001_u32 as i32 as isize;
const KEY_READ: u32 = 0x0002_0019;
const KEY_WRITE: u32 = 0x0002_0006;
const REG_SZ: u32 = 1;
const RUN_SUBKEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
const RUN_VALUE_NAME: &str = "Alleye";

const CF_UNICODETEXT: u32 = 13;
const SIIGBF_BIGGERSIZEOK: u32 = 0x01;

// {BCC18B79-BA16-442F-80C4-8A59C30C463B}
const IID_ISHELL_ITEM_IMAGE_FACTORY: GUID = GUID {
    data1: 0xbcc1_8b79,
    data2: 0xba16,
    data3: 0x442f,
    data4: [0x80, 0xc4, 0x8a, 0x59, 0xc3, 0x0c, 0x46, 0x3b],
};

#[repr(C)]
struct NotifyIconDataW {
    cb_size: u32,
    hwnd: HWND,
    uid: u32,
    u_flags: u32,
    u_callback_message: u32,
    h_icon: HICON,
    sz_tip: [u16; 128],
    dw_state: u32,
    dw_state_mask: u32,
    sz_info: [u16; 256],
    u_timeout_or_version: u32,
    sz_info_title: [u16; 64],
    dw_info_flags: u32,
    guid_item: GUID,
    h_balloon_icon: HICON,
}

#[link(name = "shell32")]
extern "system" {
    fn Shell_NotifyIconW(dw_message: u32, lp_data: *const NotifyIconDataW) -> i32;
    fn ShellExecuteW(
        hwnd: HWND,
        lp_operation: *const u16,
        lp_file: *const u16,
        lp_parameters: *const u16,
        lp_directory: *const u16,
        n_show_cmd: i32,
    ) -> isize;
    fn ILCreateFromPathW(psz_path: *const u16) -> *mut c_void;
    fn ILFree(pidl: *mut c_void);
    fn SHOpenFolderAndSelectItems(
        pidl_folder: *const c_void,
        cidl: u32,
        apidl: *const *const c_void,
        dw_flags: u32,
    ) -> i32;
    fn SHCreateItemFromParsingName(
        psz_path: *const u16,
        pbc: *mut c_void,
        riid: *const GUID,
        ppv: *mut *mut c_void,
    ) -> i32;
}

#[link(name = "advapi32")]
extern "system" {
    fn RegOpenKeyExW(
        hkey: isize,
        lp_sub_key: *const u16,
        ul_options: u32,
        sam_desired: u32,
        phk_result: *mut isize,
    ) -> i32;
    fn RegQueryValueExW(
        hkey: isize,
        lp_value_name: *const u16,
        lp_reserved: *mut u32,
        lp_type: *mut u32,
        lp_data: *mut u8,
        lpcb_data: *mut u32,
    ) -> i32;
    fn RegSetValueExW(
        hkey: isize,
        lp_value_name: *const u16,
        reserved: u32,
        dw_type: u32,
        lp_data: *const u8,
        cb_data: u32,
    ) -> i32;
    fn RegDeleteValueW(hkey: isize, lp_value_name: *const u16) -> i32;
    fn RegCloseKey(hkey: isize) -> i32;
}

pub fn tray_add(hwnd: HWND, hicon: HICON) {
    let mut nid: NotifyIconDataW = unsafe { std::mem::zeroed() };
    nid.cb_size = std::mem::size_of::<NotifyIconDataW>() as u32;
    nid.hwnd = hwnd;
    nid.uid = TRAY_ICON_ID;
    nid.u_flags = NIF_MESSAGE | NIF_ICON | NIF_TIP;
    nid.u_callback_message = WM_APP_TRAY;
    nid.h_icon = hicon;
    let tip = wide_nul("Alleye — PC & NAS Instant Search");
    let copy_len = tip.len().min(nid.sz_tip.len());
    nid.sz_tip[..copy_len].copy_from_slice(&tip[..copy_len]);
    unsafe {
        Shell_NotifyIconW(NIM_ADD, &nid);
    }
}

pub fn tray_remove(hwnd: HWND) {
    let mut nid: NotifyIconDataW = unsafe { std::mem::zeroed() };
    nid.cb_size = std::mem::size_of::<NotifyIconDataW>() as u32;
    nid.hwnd = hwnd;
    nid.uid = TRAY_ICON_ID;
    unsafe {
        Shell_NotifyIconW(NIM_DELETE, &nid);
    }
}

pub fn is_autostart_enabled() -> bool {
    let subkey = wide_nul(RUN_SUBKEY);
    let val_name = wide_nul(RUN_VALUE_NAME);
    let mut hkey: isize = 0;
    unsafe {
        if RegOpenKeyExW(HKEY_CURRENT_USER, subkey.as_ptr(), 0, KEY_READ, &mut hkey) != 0 {
            return false;
        }
        let mut size: u32 = 0;
        let rc = RegQueryValueExW(
            hkey,
            val_name.as_ptr(),
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
            &mut size,
        );
        RegCloseKey(hkey);
        rc == 0 && size > 0
    }
}

pub fn set_autostart(enabled: bool) -> bool {
    let subkey = wide_nul(RUN_SUBKEY);
    let val_name = wide_nul(RUN_VALUE_NAME);
    let mut hkey: isize = 0;
    unsafe {
        if RegOpenKeyExW(HKEY_CURRENT_USER, subkey.as_ptr(), 0, KEY_WRITE, &mut hkey) != 0 {
            return false;
        }
        let rc = if enabled {
            let Ok(exe) = std::env::current_exe() else {
                RegCloseKey(hkey);
                return false;
            };
            let cmd = format!("\"{}\" --background", exe.display());
            let cmd_w = wide_nul(&cmd);
            let byte_len = (cmd_w.len() * std::mem::size_of::<u16>()) as u32;
            RegSetValueExW(
                hkey,
                val_name.as_ptr(),
                0,
                REG_SZ,
                cmd_w.as_ptr() as *const u8,
                byte_len,
            )
        } else {
            RegDeleteValueW(hkey, val_name.as_ptr())
        };
        RegCloseKey(hkey);
        rc == 0 || (!enabled && rc == 2)
    }
}

pub fn show_about_dialog(hwnd: HWND) {
    let title = wide_nul("Thông tin — Alleye");
    let body = wide_nul(
        "Alleye v1.2.0\n\
         Tác giả: Vu Tuan Anh - base Everything Voidtool\n\n\
         Tìm kiếm tệp tốc độ cao trên PC (NTFS MFT / USN Journal)\n\
         và Synology NAS (SMB Live Sync + Incremental Refresh).\n\
         Win32 GDI thuần — 0% GPU.",
    );
    unsafe {
        MessageBoxW(hwnd, body.as_ptr(), title.as_ptr(), MB_OK | MB_ICONINFORMATION);
    }
}

pub fn wide_nul(s: &str) -> Vec<u16> {
    std::ffi::OsStr::new(s).encode_wide().chain(Some(0)).collect()
}

pub fn open_path(path: &str) {
    let op = wide_nul("open");
    let target = wide_nul(path);
    unsafe {
        ShellExecuteW(
            ptr::null_mut(),
            op.as_ptr(),
            target.as_ptr(),
            ptr::null(),
            ptr::null(),
            SW_SHOWNORMAL,
        );
    }
}

/// Opens Windows Explorer with the exact target file or folder selected.
pub fn reveal_in_explorer(path: &str) {
    let target = wide_nul(path);
    unsafe {
        let pidl = ILCreateFromPathW(target.as_ptr());
        if !pidl.is_null() {
            let hr = SHOpenFolderAndSelectItems(pidl, 0, ptr::null(), 0);
            ILFree(pidl);
            if hr >= 0 {
                return;
            }
        }
    }
    let _ = Command::new("explorer.exe")
        .raw_arg(format!("/select,\"{path}\""))
        .spawn();
}

pub fn copy_to_clipboard(hwnd: HWND, text: &str) {
    let utf16 = wide_nul(text);
    let byte_len = utf16.len() * std::mem::size_of::<u16>();
    unsafe {
        if OpenClipboard(hwnd) == 0 {
            return;
        }
        EmptyClipboard();
        let hmem = GlobalAlloc(GMEM_MOVEABLE, byte_len);
        if !hmem.is_null() {
            let dst = GlobalLock(hmem) as *mut u16;
            if !dst.is_null() {
                ptr::copy_nonoverlapping(utf16.as_ptr(), dst, utf16.len());
                GlobalUnlock(hmem);
                if SetClipboardData(CF_UNICODETEXT, hmem).is_null() {
                    GlobalFree(hmem);
                }
            } else {
                GlobalFree(hmem);
            }
        }
        CloseClipboard();
    }
}

/// Loads a Windows shell thumbnail/icon as a GDI HBITMAP (0% GPU).
/// Caller owns the returned HBITMAP and must free it with `DeleteObject`.
/// The calling thread must have initialized COM (`CoInitializeEx`).
pub fn load_thumbnail_hbitmap(path: &str, size: i32) -> Option<HBITMAP> {
    let path_w = wide_nul(path);
    let mut factory: *mut c_void = ptr::null_mut();
    let hr = unsafe {
        SHCreateItemFromParsingName(
            path_w.as_ptr(),
            ptr::null_mut(),
            &IID_ISHELL_ITEM_IMAGE_FACTORY,
            &mut factory,
        )
    };
    if hr < 0 || factory.is_null() {
        return None;
    }

    // COM vtable: [0] QueryInterface, [1] AddRef, [2] Release, [3] GetImage
    #[repr(C)]
    struct ImageFactoryVtbl {
        query_interface: usize,
        add_ref: usize,
        release: unsafe extern "system" fn(*mut c_void) -> u32,
        get_image: unsafe extern "system" fn(*mut c_void, SIZE, u32, *mut HBITMAP) -> i32,
    }
    #[repr(C)]
    struct ImageFactory {
        vtbl: *const ImageFactoryVtbl,
    }

    let mut hbmp: HBITMAP = ptr::null_mut();
    let result = unsafe {
        let iface = &*(factory as *const ImageFactory);
        let vtbl = &*iface.vtbl;
        let hr_img = (vtbl.get_image)(
            factory,
            SIZE { cx: size, cy: size },
            SIIGBF_BIGGERSIZEOK,
            &mut hbmp,
        );
        (vtbl.release)(factory);
        hr_img
    };

    if result >= 0 && !hbmp.is_null() {
        Some(hbmp)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows_sys::Win32::Graphics::Gdi::DeleteObject;
    use windows_sys::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED};

    #[test]
    fn loads_real_bmp_thumbnail_via_shell_factory() {
        // Minimal valid 2x2 24-bit BMP (70 bytes)
        let mut bmp = Vec::with_capacity(70);
        bmp.extend_from_slice(b"BM");
        bmp.extend_from_slice(&70u32.to_le_bytes()); // file size
        bmp.extend_from_slice(&0u32.to_le_bytes()); // reserved
        bmp.extend_from_slice(&54u32.to_le_bytes()); // pixel offset
        bmp.extend_from_slice(&40u32.to_le_bytes()); // DIB header size
        bmp.extend_from_slice(&2i32.to_le_bytes()); // width
        bmp.extend_from_slice(&2i32.to_le_bytes()); // height
        bmp.extend_from_slice(&1u16.to_le_bytes()); // planes
        bmp.extend_from_slice(&24u16.to_le_bytes()); // bpp
        bmp.extend_from_slice(&0u32.to_le_bytes()); // compression
        bmp.extend_from_slice(&16u32.to_le_bytes()); // image size
        bmp.extend_from_slice(&[0u8; 16]); // ppm + colors
        bmp.extend_from_slice(&[
            255, 0, 0, 0, 255, 0, 0, 0, // row 0 (padded to 8 bytes)
            0, 0, 255, 255, 255, 255, 0, 0, // row 1 (padded to 8 bytes)
        ]);

        let path = std::env::temp_dir().join(format!("alleye_thumb_{}.bmp", std::process::id()));
        std::fs::write(&path, &bmp).unwrap();
        let path_str = path.to_string_lossy().into_owned();

        unsafe {
            CoInitializeEx(ptr::null(), COINIT_APARTMENTTHREADED as u32);
        }
        let hbmp = load_thumbnail_hbitmap(&path_str, 64);
        unsafe {
            if let Some(h) = hbmp {
                DeleteObject(h as *mut _);
            }
            CoUninitialize();
        }
        let _ = std::fs::remove_file(&path);
        assert!(hbmp.is_some(), "expected non-null HBITMAP thumbnail");
    }
}
