use crate::{programs::Launch, wide};
use std::path::{Path, PathBuf};
use windows::Win32::Foundation::{HANDLE, HGLOBAL, HWND};
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance, CoTaskMemFree};
use windows::Win32::System::DataExchange::*;
use windows::Win32::System::Memory::*;
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{PCWSTR, Result};

pub fn message(owner: Option<HWND>, title: &str, body: &str) {
    unsafe {
        MessageBoxW(
            owner,
            PCWSTR(wide(body).as_ptr()),
            PCWSTR(wide(title).as_ptr()),
            MB_OK | MB_ICONINFORMATION,
        );
    }
}

pub fn confirm(owner: HWND, title: &str, body: &str) -> bool {
    unsafe {
        MessageBoxW(
            Some(owner),
            PCWSTR(wide(body).as_ptr()),
            PCWSTR(wide(title).as_ptr()),
            MB_YESNO | MB_ICONWARNING | MB_DEFBUTTON2,
        ) == IDYES
    }
}

pub fn launch(
    owner: HWND,
    verb: &str,
    path: &Path,
    args: &str,
    waitable: bool,
) -> Result<Option<HANDLE>> {
    let verb = wide(verb);
    let path = wide(path);
    let args = wide(args);
    let mut info = SHELLEXECUTEINFOW {
        cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOASYNC
            | SEE_MASK_FLAG_NO_UI
            | if waitable { SEE_MASK_NOCLOSEPROCESS } else { 0 }
            | if verb.as_slice() == wide("properties") {
                SEE_MASK_INVOKEIDLIST
            } else {
                0
            },
        hwnd: owner,
        lpVerb: PCWSTR(verb.as_ptr()),
        lpFile: PCWSTR(path.as_ptr()),
        lpParameters: PCWSTR(args.as_ptr()),
        nShow: SW_SHOWNORMAL.0,
        ..Default::default()
    };
    unsafe {
        ShellExecuteExW(&mut info)?;
    }
    Ok((!info.hProcess.is_invalid()).then_some(info.hProcess))
}

pub fn uninstall(owner: HWND, command: &Launch) -> Result<Option<HANDLE>> {
    launch(owner, "open", &command.exe, &command.arguments, true)
}

pub fn reveal(owner: HWND, path: &Path) -> Result<()> {
    unsafe {
        let item = ILCreateFromPathW(PCWSTR(wide(path).as_ptr()));
        if item.is_null() {
            return launch(owner, "open", path.parent().unwrap_or(path), "", false).map(|_| ());
        }
        let result = SHOpenFolderAndSelectItems(item, None, 0);
        ILFree(Some(item));
        result
    }
}

pub fn folder_dialog(owner: HWND) -> Result<PathBuf> {
    unsafe {
        let dialog: IFileOpenDialog =
            CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER)?;
        dialog.SetOptions(dialog.GetOptions()? | FOS_PICKFOLDERS | FOS_FORCEFILESYSTEM)?;
        dialog.Show(Some(owner))?;
        let path = dialog.GetResult()?.GetDisplayName(SIGDN_FILESYSPATH)?;
        use std::os::windows::ffi::OsStringExt;
        let value = PathBuf::from(std::ffi::OsString::from_wide(path.as_wide()));
        CoTaskMemFree(Some(path.0.cast()));
        Ok(value)
    }
}

pub fn delete(owner: HWND, path: &Path, recycle: bool) -> Result<bool> {
    unsafe {
        let operation: IFileOperation =
            CoCreateInstance(&FileOperation, None, CLSCTX_INPROC_SERVER)?;
        operation.SetOwnerWindow(owner)?;
        let flags = if recycle {
            FOF_ALLOWUNDO | FOFX_ADDUNDORECORD | FOFX_RECYCLEONDELETE | FOF_WANTNUKEWARNING
        } else {
            FILEOPERATION_FLAGS(0)
        };
        operation.SetOperationFlags(flags)?;
        let item: IShellItem = SHCreateItemFromParsingName(PCWSTR(wide(path).as_ptr()), None)?;
        operation.DeleteItem(&item, None)?;
        operation.PerformOperations()?;
        Ok(!operation.GetAnyOperationsAborted()?.as_bool())
    }
}

pub fn empty_bin(owner: HWND) -> Result<()> {
    unsafe { SHEmptyRecycleBinW(Some(owner), None, SHERB_NOSOUND) }
}

pub fn copy(owner: HWND, path: &Path) -> Result<()> {
    let text = wide(path);
    let size = text.len() * 2;
    unsafe {
        OpenClipboard(Some(owner))?;
        let result = copy_data(&text, size);
        let _ = CloseClipboard();
        result
    }
}

unsafe fn copy_data(text: &[u16], size: usize) -> Result<()> {
    unsafe {
        EmptyClipboard()?;
        let data = GlobalAlloc(GMEM_MOVEABLE, size)?;
        let target = GlobalLock(data);
        if target.is_null() {
            let error = windows::core::Error::from_win32();
            free(data);
            return Err(error);
        }
        std::ptr::copy_nonoverlapping(text.as_ptr().cast::<u8>(), target.cast::<u8>(), size);
        let _ = GlobalUnlock(data);
        if let Err(error) = SetClipboardData(13, Some(HANDLE(data.0))) {
            free(data);
            return Err(error);
        }
        Ok(())
    }
}

fn free(data: HGLOBAL) {
    unsafe {
        let _ = windows::Win32::Foundation::GlobalFree(Some(data));
    }
}
pub fn csv_dialog(owner: HWND) -> Result<PathBuf> {
    unsafe {
        let dialog: IFileSaveDialog =
            CoCreateInstance(&FileSaveDialog, None, CLSCTX_INPROC_SERVER)?;
        dialog.SetOptions(dialog.GetOptions()? | FOS_FORCEFILESYSTEM | FOS_OVERWRITEPROMPT)?;
        dialog.SetFileName(windows::core::w!("ScannerRS.csv"))?;
        dialog.SetDefaultExtension(windows::core::w!("csv"))?;
        dialog.Show(Some(owner))?;
        let path = dialog.GetResult()?.GetDisplayName(SIGDN_FILESYSPATH)?;
        use std::os::windows::ffi::OsStringExt;
        let result = PathBuf::from(std::ffi::OsString::from_wide(path.as_wide()));
        CoTaskMemFree(Some(path.0.cast()));
        Ok(result)
    }
}

pub fn toggle_explorer() -> Result<bool> {
    use windows::Win32::System::Registry::*;
    let keys = [
        r"Software\Classes\Directory\shell\ScannerRS",
        r"Software\Classes\Drive\shell\ScannerRS",
    ];
    unsafe {
        let mut existing = HKEY::default();
        if RegOpenKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR(wide(keys[0]).as_ptr()),
            Some(0),
            KEY_READ,
            &mut existing,
        )
        .is_ok()
        {
            let _ = RegCloseKey(existing);
            for path in keys {
                let status = RegDeleteTreeW(HKEY_CURRENT_USER, PCWSTR(wide(path).as_ptr()));
                if status != windows::Win32::Foundation::ERROR_FILE_NOT_FOUND {
                    status.ok()?;
                }
            }
            return Ok(false);
        }
        let exe = std::env::current_exe().map_err(|error| {
            windows::core::Error::new(
                windows::core::HRESULT(0x80004005u32 as i32),
                error.to_string(),
            )
        })?;
        for path in keys {
            let command = format!("{path}\\command");
            for (key, value) in [
                (path, "Scanner RS".to_owned()),
                (&command, format!("\"{}\" \"%1\"", exe.display())),
            ] {
                let mut handle = HKEY::default();
                RegCreateKeyExW(
                    HKEY_CURRENT_USER,
                    PCWSTR(wide(key).as_ptr()),
                    Some(0),
                    None,
                    REG_OPTION_NON_VOLATILE,
                    KEY_WRITE,
                    None,
                    &mut handle,
                    None,
                )
                .ok()?;
                let data = wide(value);
                let bytes = std::slice::from_raw_parts(data.as_ptr().cast::<u8>(), data.len() * 2);
                let result = RegSetValueExW(handle, None, Some(0), REG_SZ, Some(bytes));
                let _ = RegCloseKey(handle);
                result.ok()?;
            }
        }
        Ok(true)
    }
}
