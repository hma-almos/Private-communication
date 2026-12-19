//! C interface used by the Flutter app. Three functions, all JSON text.

use std::ffi::{c_char, CStr, CString};

fn out(s: String) -> *mut c_char {
    CString::new(s).map(CString::into_raw).unwrap_or(std::ptr::null_mut())
}

/// Runs one command. The result must be released with `dc_free`.
///
/// # Safety
/// `request` must be a valid NUL-terminated string.
#[no_mangle]
pub unsafe extern "C" fn dc_call(request: *const c_char) -> *mut c_char {
    if request.is_null() {
        return std::ptr::null_mut();
    }
    let request = CStr::from_ptr(request).to_string_lossy().into_owned();
    let reply = std::panic::catch_unwind(|| crate::api::call_json(&request))
        .unwrap_or_else(|_| r#"{"err":"internal error"}"#.to_string());
    out(reply)
}

/// Returns the next event, or NULL when there is none.
#[no_mangle]
pub extern "C" fn dc_poll() -> *mut c_char {
    match std::panic::catch_unwind(crate::api::poll) {
        Ok(Some(e)) => out(e),
        _ => std::ptr::null_mut(),
    }
}

/// # Safety
/// `p` must come from `dc_call` or `dc_poll` and be freed only once.
#[no_mangle]
pub unsafe extern "C" fn dc_free(p: *mut c_char) {
    if !p.is_null() {
        drop(CString::from_raw(p));
    }
}
