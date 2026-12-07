use std::{cell::RefCell, ptr};

use crate::{
    BrowserEngine, MAX_ARCHIVE_BYTES,
    dispatch::{MAX_CONTROL, MAX_STAGE_CONTROL},
};

#[derive(Default)]
struct Worker {
    engine: BrowserEngine,
    control: Vec<u8>,
    archive: Vec<u8>,
    response: Vec<u8>,
}

thread_local! {
    static WORKER: RefCell<Worker> = RefCell::new(Worker::default());
}

fn buffer(len: usize) -> Option<Vec<u8>> {
    let mut bytes = Vec::new();
    bytes.try_reserve_exact(len).ok()?;
    bytes.resize(len, 0);
    Some(bytes)
}

/// Allocate worker-owned inputs, invalidating any previous buffers.
#[unsafe(no_mangle)]
pub extern "C" fn peppy_plugin_browser_prepare(control_len: usize, archive_len: usize) -> *mut u8 {
    WORKER.with_borrow_mut(|worker| {
        worker.control = Vec::new();
        worker.archive = Vec::new();
        worker.response = Vec::new();
        if control_len == 0
            || control_len > MAX_CONTROL
            || archive_len > MAX_ARCHIVE_BYTES
            || (archive_len != 0 && control_len > MAX_STAGE_CONTROL)
        {
            worker.engine.candidate = None;
            return ptr::null_mut();
        }
        let Some(control) = buffer(control_len) else {
            worker.engine.candidate = None;
            return ptr::null_mut();
        };
        let Some(archive) = buffer(archive_len) else {
            worker.engine.candidate = None;
            return ptr::null_mut();
        };
        worker.control = control;
        worker.archive = archive;
        worker.control.as_mut_ptr()
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn peppy_plugin_browser_archive_ptr() -> *mut u8 {
    WORKER.with_borrow_mut(|worker| {
        if worker.archive.is_empty() {
            ptr::null_mut()
        } else {
            worker.archive.as_mut_ptr()
        }
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn peppy_plugin_browser_dispatch() -> *const u8 {
    WORKER.with_borrow_mut(|worker| {
        let control = std::mem::take(&mut worker.control);
        let archive = std::mem::take(&mut worker.archive);
        worker.response = worker.engine.dispatch(&control, &archive);
        worker.response.as_ptr()
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn peppy_plugin_browser_response_len() -> usize {
    WORKER.with_borrow(|worker| worker.response.len())
}

#[unsafe(no_mangle)]
pub extern "C" fn peppy_plugin_browser_clear_buffers() {
    WORKER.with_borrow_mut(|worker| {
        worker.control = Vec::new();
        worker.archive = Vec::new();
        worker.response = Vec::new();
    });
}
