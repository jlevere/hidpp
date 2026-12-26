use std::{sync::Arc, time::Duration};

use hidpp::{DeviceIndex, features::root, report::LongReport, types::SoftwareId};
use hidpp_transport::{
    TransportError,
    native::{NativeEnumerator, NativeTransport},
};

use crate::{Device, DeviceError};

pub(super) struct Responder {
    pub(super) index: DeviceIndex,
    pub(super) version: (u8, u8),
}

async fn probe(
    mut request: impl AsyncFnMut(LongReport) -> Result<LongReport, TransportError>,
    first_only: bool,
) -> Result<Vec<Responder>, DeviceError> {
    let mut found = Vec::new();
    for (i, &index) in DeviceIndex::PROBE_ORDER.iter().enumerate() {
        // Give each address its own software ID to isolate late responses.
        let ping = root::encode_ping(index, SoftwareId::new(i as u8 + 1));
        let response = match tokio::time::timeout(Duration::from_millis(300), request(ping)).await {
            Ok(Ok(response)) => response,
            Err(_) | Ok(Err(TransportError::Timeout)) => continue,
            Ok(Err(error)) => return Err(error.into()),
        };
        if let Ok(version) = root::decode_ping(&response) {
            found.push(Responder { index, version });
            if index == DeviceIndex::BLE_DIRECT || first_only {
                break;
            }
        }
    }
    if found.is_empty() {
        return Err(DeviceError::PingFailed);
    }
    Ok(found)
}

pub struct Endpoint {
    transport: Arc<NativeTransport>,
    responder: Responder,
}

impl Endpoint {
    pub fn index(&self) -> DeviceIndex {
        self.responder.index
    }

    pub async fn connect(
        transport: Arc<NativeTransport>,
        index: DeviceIndex,
    ) -> Result<Self, DeviceError> {
        let responder = Device::ping(&transport, index).await?;
        Ok(Self {
            transport,
            responder,
        })
    }

    pub async fn open(self) -> Result<Device, DeviceError> {
        Device::from_ping(self.transport, self.responder).await
    }
}

impl Device {
    pub async fn open_first(index: Option<DeviceIndex>) -> Result<Self, DeviceError> {
        let enumerator = NativeEnumerator::discover().await?;
        let devices = enumerator.enumerate();
        let info = devices.first().ok_or(TransportError::DeviceNotFound)?;
        let transport = enumerator.connect(info).await?;
        if let Some(index) = index {
            return Self::open(transport, index).await;
        }
        let responder = probe(async |ping| transport.request(&ping).await, true)
            .await?
            .into_iter()
            .next()
            .ok_or(DeviceError::PingFailed)?;
        Self::from_ping(Arc::new(transport), responder).await
    }

    pub async fn discover(
        transport: impl Into<Arc<NativeTransport>>,
        index: Option<DeviceIndex>,
    ) -> Result<Vec<Endpoint>, DeviceError> {
        let transport = transport.into();
        let responders = match index {
            Some(index) => vec![Self::ping(&transport, index).await?],
            None => probe(async |ping| transport.request(&ping).await, false).await?,
        };
        Ok(responders
            .into_iter()
            .map(|responder| Endpoint {
                transport: Arc::clone(&transport),
                responder,
            })
            .collect())
    }

    pub async fn probe_device_index(
        transport: &NativeTransport,
    ) -> Result<DeviceIndex, DeviceError> {
        let responders = probe(async |ping| transport.request(&ping).await, true).await?;
        responders
            .first()
            .map(|r| r.index)
            .ok_or(DeviceError::PingFailed)
    }

    async fn ping(
        transport: &NativeTransport,
        index: DeviceIndex,
    ) -> Result<Responder, DeviceError> {
        let ping = root::encode_ping(index, SoftwareId::DEFAULT);
        let response = transport.request(&ping).await?;
        let version = root::decode_ping(&response).map_err(|_| DeviceError::PingFailed)?;
        Ok(Responder { index, version })
    }

    pub async fn open(
        transport: NativeTransport,
        device_index: DeviceIndex,
    ) -> Result<Self, DeviceError> {
        let responder = Self::ping(&transport, device_index).await?;
        Self::from_ping(Arc::new(transport), responder).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn direct_device_is_never_probed_as_a_receiver() -> Result<(), DeviceError> {
        let found = probe(
            async |ping| {
                assert_eq!(ping.device_index(), DeviceIndex::BLE_DIRECT);
                Ok(ping)
            },
            false,
        )
        .await?;
        assert_eq!(found.len(), 1);
        Ok(())
    }

    #[tokio::test]
    async fn scan_each_receiver_slot_once_and_keep_every_responder() -> Result<(), DeviceError> {
        let mut seen = Vec::new();
        let found = probe(
            async |mut ping| {
                let slot = ping.device_index();
                seen.push(slot);
                match slot.0 {
                    2 | 5 => {
                        ping.params_mut()[..2].copy_from_slice(&[4, slot.0]);
                        Ok(ping)
                    }
                    3 => {
                        ping.as_bytes_mut()[2] = 0xff;
                        Ok(ping)
                    }
                    _ => Err(TransportError::Timeout),
                }
            },
            false,
        )
        .await?;
        assert_eq!(seen, DeviceIndex::PROBE_ORDER);
        assert_eq!(
            found
                .iter()
                .map(|d| (d.index.0, d.version))
                .collect::<Vec<_>>(),
            [(2, (4, 2)), (5, (4, 5))]
        );
        Ok(())
    }

    #[tokio::test]
    async fn transport_loss_interrupts_discovery() {
        let result = probe(async |_| Err(TransportError::Disconnected), false).await;
        assert!(matches!(
            result,
            Err(DeviceError::Transport(TransportError::Disconnected))
        ));
    }
}
