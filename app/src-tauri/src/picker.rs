//! The "attach files" button: the Windows file dialog (IFileOpenDialog, multi-select).
use windows::Win32::Foundation::HWND;
use windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED};
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::Shell::{FileOpenDialog, IFileOpenDialog, FOS_ALLOWMULTISELECT, FOS_FILEMUSTEXIST, FOS_FORCEFILESYSTEM, SIGDN_FILESYSPATH};
use windows::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowThreadProcessId};

/// Show the dialog and return the chosen paths (empty when cancelled). Blocks until it closes, so call it from an
/// async command. The dialog runs on its own STA thread, owned by our window in front so it opens above it.
pub fn pick_files() -> Vec<String> {
    let owner = owner_window();
    std::thread::spawn(move || unsafe {
        let init = CoInitializeEx(None, COINIT_APARTMENTTHREADED).is_ok();
        let out = show(HWND(owner as *mut core::ffi::c_void)).unwrap_or_default();
        if init {
            CoUninitialize();
        }
        out
    })
    .join()
    .unwrap_or_default()
}

/// The foreground window when it is ours. Never one belonging to the calling thread: that thread waits for the
/// dialog, and a dialog cannot open over an owner that is not pumping messages.
fn owner_window() -> usize {
    unsafe {
        let w = GetForegroundWindow();
        let mut pid = 0u32;
        let tid = GetWindowThreadProcessId(w, Some(&mut pid));
        if pid == std::process::id() && tid != GetCurrentThreadId() {
            w.0 as usize
        } else {
            0
        }
    }
}

unsafe fn show(owner: HWND) -> windows::core::Result<Vec<String>> {
    let dialog: IFileOpenDialog = CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER)?;
    let options = dialog.GetOptions()?;
    dialog.SetOptions(options | FOS_ALLOWMULTISELECT | FOS_FILEMUSTEXIST | FOS_FORCEFILESYSTEM)?;
    dialog.Show(owner)?; // an error here means the user closed the dialog
    let items = dialog.GetResults()?;
    let mut out = vec![];
    for i in 0..items.GetCount()? {
        let name = items.GetItemAt(i)?.GetDisplayName(SIGDN_FILESYSPATH)?;
        if let Ok(p) = name.to_string() {
            out.push(p);
        }
        CoTaskMemFree(Some(name.0 as *const core::ffi::c_void));
    }
    Ok(out)
}
