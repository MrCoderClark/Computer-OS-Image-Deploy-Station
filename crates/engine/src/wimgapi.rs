use anyhow::{Context, Result, bail};
use std::ffi::{OsStr, c_void};
use std::os::windows::ffi::OsStrExt;
use std::path::Path;
use tracing::info;

type HANDLE = *mut c_void;
type DWORD = u32;
type BOOL = i32;
type LPCWSTR = *const u16;
type FARPROC = *const c_void;

const WIM_GENERIC_READ: DWORD = 0x80000000;
const WIM_GENERIC_WRITE: DWORD = 0x40000000;
const WIM_OPEN_EXISTING: DWORD = 3;
const WIM_CREATE_ALWAYS: DWORD = 2;
const WIM_COMPRESS_XPRESS: DWORD = 1;
#[allow(dead_code)]
const WIM_COMPRESS_LZX: DWORD = 2;

// WIMGAPI message callback constants. Defined in wimgapi.h as WM_APP + 0x147x
// where WM_APP = 0x8000, so:
//   WIM_MSG_PROGRESS (0x9478): wparam = percent 0-100,
//                              lparam = pointer to DWORD estimated ms remaining
//   WIM_MSG_PROCESS  (0x9479): per-file, wparam = path, lparam = *BOOL skip
//   WIM_MSG_SUCCESS  (0)     : returned from callback to continue
// Earlier draft of this file used 0x9470 which is nothing -- callback fired
// fine, every message hit the fallthrough and got silently dropped.
const WIM_MSG_PROGRESS: DWORD = 0x9478;
const WIM_MSG_SUCCESS: DWORD = 0;
const INVALID_CALLBACK_VALUE: DWORD = 0xFFFF_FFFF;

type WIMCreateFileFn = unsafe extern "system" fn(
    LPCWSTR, DWORD, DWORD, DWORD, DWORD, *mut DWORD,
) -> HANDLE;
type WIMSetTemporaryPathFn = unsafe extern "system" fn(HANDLE, LPCWSTR) -> BOOL;
type WIMLoadImageFn = unsafe extern "system" fn(HANDLE, DWORD) -> HANDLE;
type WIMApplyImageFn = unsafe extern "system" fn(HANDLE, LPCWSTR, DWORD) -> BOOL;
type WIMCaptureImageFn = unsafe extern "system" fn(HANDLE, LPCWSTR, DWORD) -> HANDLE;
type WIMCloseHandleFn = unsafe extern "system" fn(HANDLE) -> BOOL;
type WIMRegisterMessageCallbackFn = unsafe extern "system" fn(
    HANDLE, FARPROC, *mut c_void,
) -> DWORD;
type WIMUnregisterMessageCallbackFn = unsafe extern "system" fn(
    HANDLE, FARPROC,
) -> BOOL;
type WIMMessageCallbackFn = unsafe extern "system" fn(
    DWORD, usize, isize, *mut c_void,
) -> DWORD;

/// User-data struct passed to the C callback as pvUserData. Pinned on the
/// stack across the WIMApplyImage call so the pointer stays valid.
struct ProgressCtx {
    /// Called with percent 0-100 every time WIMGAPI emits WIM_MSG_PROGRESS.
    /// Keep the closure cheap -- it runs on the apply thread, inline with
    /// the callback, and WIMGAPI fires it often.
    cb: Box<dyn FnMut(u8) + Send>,
}

/// Diagnostic: total messages the callback has received (ANY msg_id) and
/// how many were WIM_MSG_PROGRESS specifically. Lets us tell from logs
/// whether WIMGAPI is firing the callback at all, and whether the id we
/// expect matches what it sends. Reset at the start of each apply.
static CB_TOTAL_MSGS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static CB_PROGRESS_MSGS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static CB_LAST_MSG_ID: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

unsafe extern "system" fn progress_callback(
    msg_id: DWORD,
    wparam: usize,
    _lparam: isize,
    user: *mut c_void,
) -> DWORD {
    use std::sync::atomic::Ordering;
    CB_TOTAL_MSGS.fetch_add(1, Ordering::Relaxed);
    CB_LAST_MSG_ID.store(msg_id, Ordering::Relaxed);
    if msg_id == WIM_MSG_PROGRESS {
        CB_PROGRESS_MSGS.fetch_add(1, Ordering::Relaxed);
        if !user.is_null() {
            // SAFETY: caller keeps the ProgressCtx alive for the duration of
            // the registered callback (Box pinned in the stack frame that
            // performs the apply), and only this thread touches it.
            let ctx = unsafe { &mut *(user as *mut ProgressCtx) };
            let pct = (wparam as u64).min(100) as u8;
            (ctx.cb)(pct);
        }
    }
    WIM_MSG_SUCCESS
}

pub struct WimSession {
    lib: libloading::Library,
}

impl WimSession {
    pub fn load() -> Result<Self> {
        let lib = unsafe {
            libloading::Library::new("wimgapi.dll")
                .context("Failed to load wimgapi.dll — is this running in WinPE or a system with the ADK?")?
        };
        info!("WIMGAPI loaded successfully");
        Ok(Self { lib })
    }

    /// Apply an image from a WIM onto `target_path`. When `progress` is
    /// `Some`, WIMGAPI's progress messages are routed through it as
    /// percent values (0-100) so the UI can show real sub-step progress
    /// during the long apply phase instead of sitting at a static number.
    pub fn apply_image(
        &self,
        wim_path: &Path,
        image_index: u32,
        target_path: &Path,
        progress: Option<Box<dyn FnMut(u8) + Send>>,
    ) -> Result<()> {
        info!(
            "Applying image index {} from {} to {}",
            image_index,
            wim_path.display(),
            target_path.display()
        );

        let wim_path_w = to_wide(wim_path.as_os_str());
        let target_path_w = to_wide(target_path.as_os_str());
        let temp_dir = std::env::temp_dir();
        let temp_path_w = to_wide(temp_dir.as_os_str());

        // Hold the user-data struct on the stack so its address is stable
        // across register -> apply -> unregister. Only constructed when a
        // progress callback was supplied.
        let mut progress_ctx: Option<ProgressCtx> = progress.map(|cb| ProgressCtx { cb });

        unsafe {
            let create_file: libloading::Symbol<WIMCreateFileFn> =
                self.lib.get(b"WIMCreateFile\0").context("WIMCreateFile not found")?;
            let set_temp: libloading::Symbol<WIMSetTemporaryPathFn> =
                self.lib.get(b"WIMSetTemporaryPath\0").context("WIMSetTemporaryPath not found")?;
            let load_image: libloading::Symbol<WIMLoadImageFn> =
                self.lib.get(b"WIMLoadImage\0").context("WIMLoadImage not found")?;
            let apply_image: libloading::Symbol<WIMApplyImageFn> =
                self.lib.get(b"WIMApplyImage\0").context("WIMApplyImage not found")?;
            let close_handle: libloading::Symbol<WIMCloseHandleFn> =
                self.lib.get(b"WIMCloseHandle\0").context("WIMCloseHandle not found")?;
            // Callback registration is best-effort: if these symbols aren't
            // present in the loaded wimgapi.dll (ancient WinPE build?), we
            // skip progress reporting rather than fail the apply.
            let reg_cb: Option<libloading::Symbol<WIMRegisterMessageCallbackFn>> =
                self.lib.get(b"WIMRegisterMessageCallback\0").ok();
            let unreg_cb: Option<libloading::Symbol<WIMUnregisterMessageCallbackFn>> =
                self.lib.get(b"WIMUnregisterMessageCallback\0").ok();

            let mut creation_result: DWORD = 0;
            let wim_handle = create_file(
                wim_path_w.as_ptr(),
                WIM_GENERIC_READ,
                WIM_OPEN_EXISTING,
                0,
                0,
                &mut creation_result,
            );

            if wim_handle.is_null() {
                bail!("WIMCreateFile failed for {}", wim_path.display());
            }

            let result = set_temp(wim_handle, temp_path_w.as_ptr());
            if result == 0 {
                close_handle(wim_handle);
                bail!("WIMSetTemporaryPath failed");
            }

            // Reset the diagnostic counters so logs after this apply reflect
            // only this apply's messages.
            use std::sync::atomic::Ordering;
            CB_TOTAL_MSGS.store(0, Ordering::Relaxed);
            CB_PROGRESS_MSGS.store(0, Ordering::Relaxed);
            CB_LAST_MSG_ID.store(0, Ordering::Relaxed);

            // Register the progress callback BEFORE loading the image. Pass
            // NULL for hWim so the callback fires for every WIMGAPI
            // operation in this process -- the per-handle variant was
            // hit-or-miss across WinPE builds in testing, and we only ever
            // have one apply running at a time.
            let cb_proc = progress_callback as WIMMessageCallbackFn as FARPROC;
            let mut registered = false;
            if reg_cb.is_none() {
                info!("wimgapi.dll does not export WIMRegisterMessageCallback; proceeding without progress");
            }
            if let (Some(reg), Some(ctx)) = (&reg_cb, progress_ctx.as_mut()) {
                let user_data = ctx as *mut ProgressCtx as *mut c_void;
                let id = reg(std::ptr::null_mut(), cb_proc, user_data);
                if id != INVALID_CALLBACK_VALUE {
                    registered = true;
                    info!("WIMGAPI progress callback registered (id = {id})");
                } else {
                    info!("WIMRegisterMessageCallback returned INVALID_CALLBACK_VALUE; proceeding without progress");
                }
            }

            let image_handle = load_image(wim_handle, image_index);
            if image_handle.is_null() {
                if registered {
                    if let Some(unreg) = &unreg_cb { let _ = unreg(wim_handle, cb_proc); }
                }
                close_handle(wim_handle);
                bail!("WIMLoadImage failed for index {image_index}");
            }

            info!("Applying image to {}...", target_path.display());
            let result = apply_image(image_handle, target_path_w.as_ptr(), 0);

            if registered {
                if let Some(unreg) = &unreg_cb {
                    let _ = unreg(std::ptr::null_mut(), cb_proc);
                }
            }

            // Post-apply diagnostic: how many messages did the callback see,
            // and what was the last msg_id? If total is 0 the callback never
            // fired at all (symbol issue, bad proc pointer, or similar). If
            // total > 0 but progress_msgs == 0 then messages are firing but
            // not with WIM_MSG_PROGRESS -- LAST_MSG_ID tells us what we're
            // getting instead.
            let total = CB_TOTAL_MSGS.load(Ordering::Relaxed);
            let progress = CB_PROGRESS_MSGS.load(Ordering::Relaxed);
            let last_id = CB_LAST_MSG_ID.load(Ordering::Relaxed);
            info!("WIMGAPI callback stats: total_msgs={total}, progress_msgs={progress}, last_msg_id=0x{last_id:x}");

            if result == 0 {
                close_handle(image_handle);
                close_handle(wim_handle);
                bail!("WIMApplyImage failed");
            }

            info!("Image applied successfully");
            close_handle(image_handle);
            close_handle(wim_handle);
        }

        // Ensure the context lives until after unregister.
        drop(progress_ctx);
        Ok(())
    }

    pub fn capture_image(
        &self,
        wim_path: &Path,
        source_path: &Path,
    ) -> Result<()> {
        info!(
            "Capturing {} to {}",
            source_path.display(),
            wim_path.display()
        );

        let wim_path_w = to_wide(wim_path.as_os_str());
        let source_path_w = to_wide(source_path.as_os_str());
        let temp_dir = std::env::temp_dir();
        let temp_path_w = to_wide(temp_dir.as_os_str());

        unsafe {
            let create_file: libloading::Symbol<WIMCreateFileFn> =
                self.lib.get(b"WIMCreateFile\0").context("WIMCreateFile not found")?;
            let set_temp: libloading::Symbol<WIMSetTemporaryPathFn> =
                self.lib.get(b"WIMSetTemporaryPath\0").context("WIMSetTemporaryPath not found")?;
            let capture_image: libloading::Symbol<WIMCaptureImageFn> =
                self.lib.get(b"WIMCaptureImage\0").context("WIMCaptureImage not found")?;
            let close_handle: libloading::Symbol<WIMCloseHandleFn> =
                self.lib.get(b"WIMCloseHandle\0").context("WIMCloseHandle not found")?;

            let mut creation_result: DWORD = 0;
            let wim_handle = create_file(
                wim_path_w.as_ptr(),
                WIM_GENERIC_WRITE,
                WIM_CREATE_ALWAYS,
                WIM_COMPRESS_XPRESS,
                0,
                &mut creation_result,
            );

            if wim_handle.is_null() {
                bail!("WIMCreateFile failed for {}", wim_path.display());
            }

            let result = set_temp(wim_handle, temp_path_w.as_ptr());
            if result == 0 {
                close_handle(wim_handle);
                bail!("WIMSetTemporaryPath failed");
            }

            info!("Capturing from {}...", source_path.display());
            let image_handle = capture_image(wim_handle, source_path_w.as_ptr(), 0);
            if image_handle.is_null() {
                close_handle(wim_handle);
                bail!("WIMCaptureImage failed");
            }

            info!("Capture completed successfully");
            close_handle(image_handle);
            close_handle(wim_handle);
        }

        Ok(())
    }
}

fn to_wide(s: &OsStr) -> Vec<u16> {
    s.encode_wide().chain(std::iter::once(0)).collect()
}
