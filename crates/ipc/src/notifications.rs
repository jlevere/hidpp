#![allow(unsafe_code)]

use std::ffi::CStr;

use block2::{Block, RcBlock};
use dispatch2::{DispatchQueue, DispatchQueueAttr};
use tokio::sync::mpsc::Sender;

unsafe extern "C" {
    fn notify_post(name: *const std::ffi::c_char) -> u32;
    fn notify_register_dispatch(
        name: *const std::ffi::c_char,
        token: *mut i32,
        queue: &DispatchQueue,
        handler: &Block<dyn Fn(i32)>,
    ) -> u32;
    fn notify_cancel(token: i32) -> u32;
}

pub struct Watcher(i32);

pub fn watch_power(tx: Sender<()>) -> Option<Watcher> {
    watch(c"com.apple.system.powermanagement.systempowerstate", tx)
}

const READY: &CStr = c"com.jlevere.hidpp.service-ready";

pub fn announce_ready() {
    // SAFETY: READY is a static NUL-terminated string.
    let status = unsafe { notify_post(READY.as_ptr()) };
    if status != 0 {
        tracing::warn!(status, "failed to announce service readiness");
    }
}

pub fn watch_ready(tx: Sender<()>) -> Option<Watcher> {
    watch(READY, tx)
}

fn watch(name: &CStr, tx: Sender<()>) -> Option<Watcher> {
    let queue = DispatchQueue::new("hidpp.notifications", DispatchQueueAttr::SERIAL);
    let callback = RcBlock::new(move |_: i32| {
        let _ = tx.try_send(());
    });
    let mut token = 0;
    // SAFETY: notify retains the queue and copies the block. Its only capture
    // is an owned, thread-safe sender, including for callbacks already queued at cancellation.
    let status = unsafe { notify_register_dispatch(name.as_ptr(), &mut token, &queue, &callback) };
    if status != 0 {
        tracing::warn!(status, ?name, "notifications unavailable");
        return None;
    }
    Some(Watcher(token))
}

impl Drop for Watcher {
    fn drop(&mut self) {
        // SAFETY: the token comes from one successful registration and has one owner.
        unsafe { notify_cancel(self.0) };
    }
}
