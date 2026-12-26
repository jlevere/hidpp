use std::time::Duration;

use async_hid::AsyncHidWrite;
use hidpp::{
    DeviceIndex, ShortReport,
    receiver::{self, Link},
    report::REPORT_ID_SHORT,
};
use tokio::sync::{broadcast, watch};

use crate::TransportError;

pub(super) struct Router {
    slots: [watch::Sender<Option<Link>>; 6],
    replies: broadcast::Sender<ShortReport>,
}

pub(super) struct Receiver {
    slots: [watch::Receiver<Option<Link>>; 6],
    replies: broadcast::Receiver<ShortReport>,
}

pub(super) fn channel() -> (Router, Receiver) {
    let slots = std::array::from_fn(|_| watch::channel(None).0);
    let (tx, rx) = broadcast::channel(4);
    let receiver = Receiver {
        slots: slots.each_ref().map(watch::Sender::subscribe),
        replies: rx,
    };
    (Router { slots, replies: tx }, receiver)
}

impl Router {
    pub(super) fn route(&self, payload: &[u8]) {
        let mut report = ShortReport::new();
        report.as_bytes_mut()[1..].copy_from_slice(payload);
        if let Some((slot, link)) = receiver::link_change(&report) {
            // A sleep and wake can both arrive while the slot is opening.
            // Even if the final value is unchanged, invalidate that session.
            self.slots[usize::from(slot.0 - 1)].send_replace(Some(link));
        } else if report.device_index().0 == 0xff {
            let _ = self.replies.send(report);
        }
    }
}

impl Receiver {
    pub(super) fn link(&self, index: DeviceIndex) -> Option<watch::Receiver<Option<Link>>> {
        self.slots
            .get(usize::from(index.0.checked_sub(1)?))
            .cloned()
    }

    pub(super) async fn enable(
        &self,
        writer: &mut impl AsyncHidWrite,
    ) -> Result<(), TransportError> {
        let reply = self.register(writer, receiver::READ_FLAGS).await?;
        if let Some(update) = receiver::enable_wireless(&reply) {
            self.register(writer, update).await?;
        }
        Ok(())
    }

    async fn register(
        &self,
        writer: &mut impl AsyncHidWrite,
        request: [u8; 7],
    ) -> Result<ShortReport, TransportError> {
        let mut replies = self.replies.resubscribe();
        tokio::time::timeout(Duration::from_millis(500), async {
            writer.write_output_report(&request).await?;
            loop {
                let reply = replies
                    .recv()
                    .await
                    .map_err(|_| TransportError::Disconnected)?;
                match reply.as_bytes() {
                    [REPORT_ID_SHORT, 0xff, op, 0, ..] if *op == request[2] => return Ok(reply),
                    [REPORT_ID_SHORT, 0xff, 0x8f, op, 0, code, _] if *op == request[2] => {
                        return Err(TransportError::Io(format!(
                            "receiver flags error {code:#04x}"
                        )));
                    }
                    _ => {}
                }
            }
        })
        .await
        .map_err(|_| TransportError::Timeout)?
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Register {
        router: Router,
        flags: [u8; 3],
        writes: usize,
    }

    impl AsyncHidWrite for Register {
        async fn write_output_report(&mut self, bytes: &[u8]) -> async_hid::HidResult<()> {
            if bytes[2] == 0x80 {
                self.writes += 1;
                self.flags.copy_from_slice(&bytes[4..7]);
            } else {
                assert_eq!(bytes, receiver::READ_FLAGS);
            }
            let [a, b, c] = self.flags;
            self.router.route(&[3, 0x41, 4, 2, 0, 0]);
            self.router.route(&[0xff, bytes[2], 0, a, b, c]);
            Ok(())
        }
    }

    #[tokio::test]
    async fn subscribe_preserves_existing_flags_and_captures_early_wake()
    -> Result<(), TransportError> {
        let (router, events) = channel();
        let mut register = Register {
            router,
            flags: [4, 0x08, 7],
            writes: 0,
        };
        events.enable(&mut register).await?;
        assert_eq!(register.flags, [4, 0x09, 7]);
        events.enable(&mut register).await?;
        assert_eq!(register.writes, 1);
        let mut link = events
            .link(DeviceIndex(3))
            .ok_or(TransportError::DeviceNotFound)?;
        assert!(matches!(link.has_changed(), Ok(true)));
        assert_eq!(*link.borrow_and_update(), Some(Link::Online));
        assert!(
            events
                .link(DeviceIndex(2))
                .is_some_and(|rx| matches!(rx.has_changed(), Ok(false)))
        );
        Ok(())
    }
}
