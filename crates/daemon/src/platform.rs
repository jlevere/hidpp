#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
mod macos {
    use block2::{Block, RcBlock};
    use dispatch2::{DispatchQueue, DispatchQueueAttr};
    use objc2_core_foundation::CFString;
    use objc2_io_kit::{
        IOPMAssertionCreateWithName, IOPMAssertionID, IOPMAssertionRelease, kIOPMAssertionLevelOn,
    };

    unsafe extern "C" {
        fn notify_register_dispatch(
            name: *const std::ffi::c_char,
            token: *mut i32,
            queue: &DispatchQueue,
            handler: &Block<dyn Fn(i32)>,
        ) -> u32;
        fn notify_cancel(token: i32) -> u32;
    }

    pub struct WakeWatcher(i32);

    pub fn watch_power(tx: tokio::sync::mpsc::Sender<()>) -> Option<WakeWatcher> {
        let name = c"com.apple.system.powermanagement.systempowerstate";
        let queue = DispatchQueue::new("hidppd.power", DispatchQueueAttr::SERIAL);
        let callback = RcBlock::new(move |_: i32| {
            let _ = tx.try_send(());
        });
        let mut token = 0;
        // SAFETY: notify retains the queue and copies the block. Its only capture
        // is an owned, thread-safe sender, including for callbacks already queued at cancellation.
        let status =
            unsafe { notify_register_dispatch(name.as_ptr(), &mut token, &queue, &callback) };
        if status != 0 {
            tracing::warn!(status, "power notifications unavailable");
            return None;
        }
        Some(WakeWatcher(token))
    }

    impl Drop for WakeWatcher {
        fn drop(&mut self) {
            // SAFETY: the token comes from one successful registration and has one owner.
            unsafe { notify_cancel(self.0) };
        }
    }

    pub struct PowerAssertion(IOPMAssertionID);

    impl PowerAssertion {
        pub fn prevent_idle_sleep(reason: &str) -> Option<Self> {
            let kind = CFString::from_str("PreventUserIdleSystemSleep");
            let reason = CFString::from_str(reason);
            let mut id = 0;
            // SAFETY: both strings and the writable assertion ID live through the call.
            let result = unsafe {
                IOPMAssertionCreateWithName(
                    Some(&kind),
                    kIOPMAssertionLevelOn,
                    Some(&reason),
                    &mut id,
                )
            };
            (result == 0).then(|| Self(id))
        }
    }

    impl Drop for PowerAssertion {
        fn drop(&mut self) {
            IOPMAssertionRelease(self.0);
        }
    }
}

#[cfg(target_os = "macos")]
pub use macos::{PowerAssertion, watch_power};
