#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
mod macos {
    use objc2_core_foundation::CFString;
    use objc2_io_kit::{
        IOPMAssertionCreateWithName, IOPMAssertionID, IOPMAssertionRelease, kIOPMAssertionLevelOn,
    };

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
pub use macos::PowerAssertion;
