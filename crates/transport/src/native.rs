#[cfg(target_os = "macos")]
mod macos;
mod receiver;
#[cfg(not(target_os = "macos"))]
use async_hid::DeviceWriter;
#[cfg(target_os = "macos")]
use macos::DeviceWriter;

use std::time::Duration;

use async_hid::{AsyncHidRead, AsyncHidWrite, Device, DeviceEvent, DeviceId, HidBackend, HidError};
use futures_lite::{Stream, StreamExt, future::block_on, stream};
use hidpp::{
    DeviceIndex,
    receiver::Link,
    report::{LongReport, REPORT_ID_LONG, REPORT_ID_SHORT},
};
use tokio::sync::{Mutex, broadcast, mpsc, watch};

use crate::{DeviceInfo, TransportError};

pub use NativeEnumerator as HidapiEnumerator;
pub use NativeTransport as HidapiTransport;

fn is_hidpp(device: &Device) -> bool {
    device.vendor_id == 0x046d && matches!(device.usage_page, 0xff43 | 0xff00)
}

fn path(id: &DeviceId) -> String {
    match id {
        #[cfg(target_os = "macos")]
        DeviceId::RegistryEntryId(id) => format!("DevSrvsID:{id}"),
        #[cfg(target_os = "linux")]
        DeviceId::DevPath(path) => path.to_string_lossy().into_owned(),
        #[cfg(target_os = "windows")]
        DeviceId::UncPath(path) => path.to_string_lossy(),
        other => format!("{other:?}"),
    }
}

impl From<HidError> for TransportError {
    fn from(error: HidError) -> Self {
        match error {
            HidError::Disconnected | HidError::NotConnected => Self::Disconnected,
            other => Self::Io(other.to_string()),
        }
    }
}

pub struct Interface(Device);

impl Interface {
    pub fn path(&self) -> String {
        path(&self.0.id)
    }

    pub async fn connect(&self) -> Result<NativeTransport, TransportError> {
        NativeTransport::open(&self.0).await
    }
}

pub enum InterfaceChange {
    Added(Interface),
    Removed(String),
}

pub fn changes() -> Result<impl Stream<Item = InterfaceChange>, TransportError> {
    let backend = HidBackend::default();
    let events = backend.watch()?;
    Ok(stream::unfold(
        (backend, events),
        |(backend, mut events)| async move {
            loop {
                let change = match events.next().await? {
                    DeviceEvent::Connected(id) => {
                        // Collections with the same OS path share a single HID reader.
                        let Ok(mut devices) = backend.query_devices(&id).await else {
                            continue;
                        };
                        let Some(device) = devices.find(is_hidpp) else {
                            continue;
                        };
                        InterfaceChange::Added(Interface(device))
                    }
                    DeviceEvent::Disconnected(id) => InterfaceChange::Removed(path(&id)),
                };
                return Some((change, (backend, events)));
            }
        },
    ))
}

pub fn watch_arrivals(tx: mpsc::Sender<()>) -> Result<(), TransportError> {
    let events = changes()?;
    tokio::spawn(async move {
        tokio::pin!(events);
        loop {
            tokio::select! {
                _ = tx.closed() => break,
                event = events.next() => match event {
                    Some(InterfaceChange::Added(_)) => { let _ = tx.try_send(()); }
                    Some(InterfaceChange::Removed(_)) => {}
                    None => break,
                }
            }
        }
    });
    Ok(())
}

pub struct NativeEnumerator {
    devices: Vec<Device>,
}

impl NativeEnumerator {
    pub fn new() -> Result<Self, TransportError> {
        block_on(Self::discover())
    }

    pub async fn discover() -> Result<Self, TransportError> {
        let backend = HidBackend::default();
        let devices = backend.enumerate().await?.filter(is_hidpp).collect().await;
        Ok(Self { devices })
    }

    pub fn into_interfaces(self) -> impl Iterator<Item = Interface> {
        self.devices.into_iter().map(Interface)
    }

    pub fn enumerate(&self) -> Vec<DeviceInfo> {
        self.devices
            .iter()
            .map(|dev| DeviceInfo {
                vendor_id: dev.vendor_id,
                product_id: dev.product_id,
                name: (!dev.name.is_empty()).then(|| dev.name.clone()),
                path: path(&dev.id),
            })
            .collect()
    }

    pub fn open(&self, info: &DeviceInfo) -> Result<NativeTransport, TransportError> {
        block_on(self.connect(info))
    }

    pub async fn connect(&self, info: &DeviceInfo) -> Result<NativeTransport, TransportError> {
        let device = self
            .devices
            .iter()
            .find(|d| path(&d.id) == info.path)
            .ok_or(TransportError::DeviceNotFound)?;
        NativeTransport::open(device).await
    }
}

// The reader owns the senders. A read failure closes all subscriptions,
// even when the session is still holding its transport.
pub struct NativeTransport {
    writer: Mutex<DeviceWriter>,
    receiver: receiver::Receiver,
    product_id: u16,
    replies: broadcast::Receiver<LongReport>,
    notifications: broadcast::Receiver<LongReport>,
    reader: tokio::task::JoinHandle<()>,
}

impl Drop for NativeTransport {
    fn drop(&mut self) {
        self.reader.abort();
    }
}

impl NativeTransport {
    async fn open(device: &Device) -> Result<Self, TransportError> {
        #[cfg(target_os = "macos")]
        let (reader, writer) = (
            device.open_readable().await?,
            DeviceWriter::open(&device.id).await?,
        );
        #[cfg(not(target_os = "macos"))]
        let (reader, writer) = device.open().await?;
        let (reply_tx, replies) = broadcast::channel(16);
        let (notification_tx, notifications) = broadcast::channel(64);
        let (router, receiver) = receiver::channel();
        let reader = tokio::spawn(read_reports(reader, reply_tx, notification_tx, router));
        Ok(Self {
            writer: Mutex::new(writer),
            receiver,
            product_id: device.product_id,
            replies,
            notifications,
            reader,
        })
    }

    pub fn product_id(&self) -> u16 {
        self.product_id
    }

    pub fn slot_link(&self, slot: DeviceIndex) -> Option<watch::Receiver<Option<Link>>> {
        self.receiver.link(slot)
    }

    pub async fn enable_link_events(&self) -> Result<(), TransportError> {
        // Only issue HID++ 1.0 register commands to known Unifying/Bolt receivers.
        if matches!(self.product_id, 0xc52b | 0xc532 | 0xc548) {
            self.receiver.enable(&mut *self.writer.lock().await).await?;
        }
        Ok(())
    }

    pub async fn request(&self, report: &LongReport) -> Result<LongReport, TransportError> {
        // Serialize transactions: two requests with the same header cannot
        // be distinguished on the wire. Cancellation drops the subscription.
        let mut writer = self.writer.lock().await;
        transact(&mut *writer, &self.replies, report).await
    }

    pub async fn send(&self, report: &LongReport) -> Result<(), TransportError> {
        self.writer
            .lock()
            .await
            .write_output_report(report.as_ref())
            .await?;
        Ok(())
    }

    pub fn subscribe(&self) -> broadcast::Receiver<LongReport> {
        self.notifications.resubscribe()
    }
}

async fn transact(
    writer: &mut impl AsyncHidWrite,
    replies: &broadcast::Receiver<LongReport>,
    report: &LongReport,
) -> Result<LongReport, TransportError> {
    let mut replies = replies.resubscribe();
    tokio::time::timeout(Duration::from_secs(2), async {
        writer.write_output_report(report.as_ref()).await?;
        loop {
            match replies.recv().await {
                Ok(reply) if reply.matches_request(report) => return Ok(reply),
                Ok(_) => {}
                Err(broadcast::error::RecvError::Closed) => {
                    return Err(TransportError::Disconnected);
                }
                Err(broadcast::error::RecvError::Lagged(_)) => {
                    return Err(TransportError::Io("response buffer overrun".into()));
                }
            }
        }
    })
    .await
    .map_err(|_| TransportError::Timeout)?
}

async fn read_reports(
    mut reader: impl AsyncHidRead,
    replies: broadcast::Sender<LongReport>,
    notifications: broadcast::Sender<LongReport>,
    router: receiver::Router,
) {
    let mut buf = [0; 64];
    while let Ok(n) = reader.read_input_report(&mut buf).await {
        let report = match &buf[..n] {
            [] => break,
            [REPORT_ID_SHORT, ..] if n >= 7 => {
                router.route(&buf[1..7]);
                continue;
            }
            payload if n == 6 => {
                router.route(payload);
                continue;
            }
            [REPORT_ID_LONG, ..] if n >= 20 => LongReport::from_bytes(&buf[..20]),
            // Some backends strip the report ID.
            payload if n == 19 => {
                let mut report = LongReport::new();
                report.as_bytes_mut()[1..].copy_from_slice(payload);
                Some(report)
            }
            _ => None,
        };
        if let Some(report) = report {
            let target = if report.is_notification() {
                &notifications
            } else {
                &replies
            };
            let _ = target.send(report);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct ImmediateReply(broadcast::Sender<LongReport>);

    impl AsyncHidWrite for ImmediateReply {
        async fn write_output_report(&mut self, bytes: &[u8]) -> async_hid::HidResult<()> {
            let mut response = LongReport::new();
            response.as_bytes_mut().copy_from_slice(bytes);
            response.as_bytes_mut()[1] = 2;
            let _ = self.0.send(response.clone());
            response.as_bytes_mut()[1] = bytes[1];
            response.as_bytes_mut()[4] = 42;
            let _ = self.0.send(response);
            Ok(())
        }
    }

    #[tokio::test]
    async fn captures_immediate_reply_and_ignores_other_slots() -> Result<(), TransportError> {
        let (tx, replies) = broadcast::channel(4);
        let mut request = LongReport::new();
        request.as_bytes_mut()[..4].copy_from_slice(&[0x11, 1, 5, 0x31]);
        let _ = tx.send(request.clone());
        let reply = transact(&mut ImmediateReply(tx), &replies, &request).await?;
        assert_eq!(reply.params()[0], 42);
        Ok(())
    }

    struct Input(std::vec::IntoIter<Vec<u8>>);

    impl AsyncHidRead for Input {
        async fn read_input_report(&mut self, buf: &mut [u8]) -> async_hid::HidResult<usize> {
            let bytes = self.0.next().ok_or(HidError::Disconnected)?;
            buf[..bytes.len()].copy_from_slice(&bytes);
            Ok(bytes.len())
        }
    }

    #[tokio::test]
    async fn routes_reports_and_closes_subscribers_on_disconnect()
    -> Result<(), broadcast::error::RecvError> {
        let (reply_tx, mut replies) = broadcast::channel(2);
        let (notification_tx, mut notifications) = broadcast::channel(2);
        let mut reply = LongReport::new();
        reply.as_bytes_mut()[..4].copy_from_slice(&[0x11, 0xff, 5, 0x31]);
        let mut event = reply.clone();
        event.as_bytes_mut()[3] = 0x30;
        let input = Input(
            vec![
                vec![0x10, 1, 0x41, 4, 0x02, 0, 0],
                vec![2, 0x41, 0x10, 0x42, 0, 0],
                vec![0x12; 64],
                reply.as_ref().to_vec(),
                event.as_ref()[1..].to_vec(),
            ]
            .into_iter(),
        );
        let (router, links) = receiver::channel();
        let mut first = links
            .link(DeviceIndex(1))
            .ok_or(broadcast::error::RecvError::Closed)?;
        read_reports(input, reply_tx, notification_tx, router).await;
        assert_eq!(*first.borrow_and_update(), Some(Link::Online));
        assert!(first.changed().await.is_err());
        assert_eq!(
            links.link(DeviceIndex(2)).and_then(|r| *r.borrow()),
            Some(Link::Offline)
        );
        assert!(links.link(DeviceIndex(0xff)).is_none());
        assert_eq!(replies.recv().await?, reply);
        assert_eq!(notifications.recv().await?, event);
        assert_eq!(
            replies.recv().await,
            Err(broadcast::error::RecvError::Closed)
        );
        assert_eq!(
            notifications.resubscribe().recv().await,
            Err(broadcast::error::RecvError::Closed)
        );
        Ok(())
    }
}
