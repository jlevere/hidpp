#![allow(unsafe_code)]

use block2::RcBlock;
use objc2_app_kit::{
    NSWorkspace, NSWorkspaceDidWakeNotification, NSWorkspaceScreensDidWakeNotification,
};
use objc2_foundation::NSNotificationCenter;
use tokio::sync::mpsc::Sender;

pub fn observe(signal: Sender<()>) {
    register(&NSWorkspace::sharedWorkspace().notificationCenter(), signal);
}

fn register(center: &NSNotificationCenter, signal: Sender<()>) {
    let callback = RcBlock::new(move |_| {
        let _ = signal.try_send(());
    });
    // SAFETY: AppKit exports both notification names. With no queue or object
    // filter the callback can run on any thread and owns only a Send + Sync sender.
    // The workspace center retains the observers for the tray's lifetime.
    unsafe {
        for name in [
            NSWorkspaceDidWakeNotification,
            NSWorkspaceScreensDidWakeNotification,
        ] {
            let _ = center.addObserverForName_object_queue_usingBlock(
                Some(name),
                None,
                None,
                &callback,
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn display_only_wake_signals_and_combined_wake_coalesces() {
        let center = NSNotificationCenter::new();
        let (tx, mut rx) = tokio::sync::mpsc::channel(1);
        register(&center, tx);
        // SAFETY: Post only to a private center, with no object or user info.
        unsafe {
            center.postNotificationName_object(NSWorkspaceScreensDidWakeNotification, None);
            assert_eq!(rx.try_recv(), Ok(()));
            center.postNotificationName_object(NSWorkspaceDidWakeNotification, None);
            assert_eq!(rx.try_recv(), Ok(()));
            center.postNotificationName_object(NSWorkspaceDidWakeNotification, None);
            center.postNotificationName_object(NSWorkspaceScreensDidWakeNotification, None);
        }
        assert_eq!(rx.try_recv(), Ok(()));
        assert_eq!(
            rx.try_recv(),
            Err(tokio::sync::mpsc::error::TryRecvError::Empty)
        );
    }
}
