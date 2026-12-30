//! IOHIDDeviceSetReportWithCallback can time out on Bluetooth LE during
//! discovery. Use synchronous output on a dedicated thread, leaving input
//! callbacks and the daemon's single-threaded runtime free to make progress.
#![allow(unsafe_code)]

use std::ptr::NonNull;

use async_hid::{AsyncHidWrite, DeviceId, HidError, HidResult};
use objc2_core_foundation::{CFDictionary, CFRetained};
use objc2_io_kit::{
    IOHIDDevice, IOHIDReportType, IOObjectRelease, IORegistryEntryIDMatching,
    IOServiceGetMatchingService, kIOReturnSuccess,
};
use tokio::sync::{mpsc, oneshot};

struct Write {
    report: Vec<u8>,
    done: oneshot::Sender<HidResult<()>>,
}

pub(super) struct DeviceWriter(mpsc::Sender<Write>);

impl DeviceWriter {
    pub(super) async fn open(device: &DeviceId) -> HidResult<Self> {
        let &DeviceId::RegistryEntryId(id) = device else {
            return Err(HidError::NotConnected);
        };
        let (tx, mut rx) = mpsc::channel::<Write>(1);
        let (ready, opened) = oneshot::channel();
        std::thread::Builder::new()
            .name("hidpp-output".into())
            .spawn(move || {
                let device = match open_device(id) {
                    Ok(device) => device,
                    Err(error) => {
                        let _ = ready.send(Err(error));
                        return;
                    }
                };
                let _ = ready.send(Ok(()));
                while let Some(mut write) = rx.blocking_recv() {
                    if !write.done.is_closed() {
                        let result = write_report(&device, &mut write.report);
                        let _ = write.done.send(result);
                    }
                }
                device.close(0);
            })
            .map_err(HidError::from_backend)?;
        opened.await.map_err(|_| HidError::Disconnected)??;
        Ok(Self(tx))
    }
}

impl AsyncHidWrite for DeviceWriter {
    async fn write_output_report(&mut self, bytes: &[u8]) -> HidResult<()> {
        // Cancellation cannot reclaim a buffer while IOKit is using it.
        let (done, result) = oneshot::channel();
        self.0
            .send(Write {
                report: bytes.to_vec(),
                done,
            })
            .await
            .map_err(|_| HidError::Disconnected)?;
        result.await.map_err(|_| HidError::Disconnected)?
    }
}

fn open_device(id: u64) -> HidResult<CFRetained<IOHIDDevice>> {
    // SAFETY: Match the reader's exact registry entry. The matching call consumes
    // the dictionary. IOHIDDeviceCreate borrows the service, which we release once.
    let device = unsafe {
        let matching = IORegistryEntryIDMatching(id)
            .and_then(|dict| dict.downcast::<CFDictionary>().ok())
            .ok_or(HidError::NotConnected)?;
        let service = IOServiceGetMatchingService(0, Some(matching));
        if service == 0 {
            return Err(HidError::NotConnected);
        }
        let device = IOHIDDevice::new(None, service);
        IOObjectRelease(service);
        device.ok_or(HidError::NotConnected)?
    };
    if device.open(0) != kIOReturnSuccess {
        return Err(HidError::message("failed to open HID output"));
    }
    Ok(device)
}

fn write_report(device: &IOHIDDevice, report: &mut [u8]) -> HidResult<()> {
    let id = *report
        .first()
        .ok_or(HidError::message("empty HID++ report"))?;
    // SAFETY: All HID++ reports are numbered. Include the ID in the buffer,
    // which is exclusively borrowed for the duration of this synchronous call.
    let result = unsafe {
        device.set_report(
            IOHIDReportType::Output,
            id.into(),
            NonNull::from(&mut *report).cast(),
            report.len() as _,
        )
    };
    if result != kIOReturnSuccess {
        return Err(HidError::message(format!("HID output failed: {result:#X}")));
    }
    Ok(())
}
