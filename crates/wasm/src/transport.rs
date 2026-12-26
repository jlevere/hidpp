use std::cell::RefCell;
use std::rc::Rc;

use futures_channel::oneshot;
use futures_lite::future;
use gloo_timers::future::TimeoutFuture;
use hidpp::report::{LongReport, REPORT_ID_LONG};
use wasm_bindgen::prelude::*;
use wasm_bindgen_futures::JsFuture;

use super::{Inner, WasmDevice, reverse_feature_lookup, webhid};

pub(super) struct Pending {
    request: LongReport,
    response: oneshot::Sender<LongReport>,
}

pub(super) fn listen(inner: &Rc<RefCell<Inner>>) -> Closure<dyn FnMut(JsValue)> {
    let state = Rc::clone(inner);
    let callback = Closure::new(move |event: JsValue| {
        let event: webhid::HidInputReportEvent = event.unchecked_into();
        if event.report_id() != REPORT_ID_LONG {
            return;
        }
        let data = event.data();
        if data.byte_length() != 19 {
            return;
        }
        let mut report = LongReport::new();
        for (i, byte) in report.as_bytes_mut()[1..].iter_mut().enumerate() {
            *byte = data.get_uint8(i);
        }
        let mut inner = state.borrow_mut();
        if !report.is_from(inner.device_index) {
            return;
        }
        if let Some(i) = inner
            .pending
            .iter()
            .position(|p| report.matches_request(&p.request))
        {
            let pending = inner.pending.swap_remove(i);
            drop(inner);
            let _ = pending.response.send(report);
            return;
        }
        if !report.is_notification() {
            return;
        }
        let Some(callback) = inner.notification_callback.clone() else {
            return;
        };
        let index = report.feature_index();
        let feature = reverse_feature_lookup(&inner.features, index);
        // The user's callback can immediately issue another request.
        drop(inner);
        let obj = js_sys::Object::new();
        for (key, value) in [
            ("featureIndex", index.0.into()),
            ("featureId", feature.map_or(0, |id| id.0).into()),
            ("functionId", report.function_id().0.into()),
            ("params", js_sys::Uint8Array::from(report.params()).into()),
        ] {
            let _ = js_sys::Reflect::set(&obj, &key.into(), &value);
        }
        let _ = callback.call1(&JsValue::NULL, &obj);
    });
    inner
        .borrow()
        .device
        .add_event_listener("inputreport", &callback);
    callback
}

impl WasmDevice {
    pub(super) fn detach(&self) -> bool {
        let mut inner = self.inner.borrow_mut();
        if inner.closed {
            return false;
        }
        inner.closed = true;
        inner.pending.clear();
        inner.notification_callback = None;
        inner
            .device
            .remove_event_listener("inputreport", &self.input_callback);
        true
    }

    pub(super) async fn request_report(&self, request: &LongReport) -> Result<LongReport, JsValue> {
        let (response, receiver) = oneshot::channel();
        let device = {
            let mut inner = self.inner.borrow_mut();
            if inner.closed {
                return Err("Device closed".into());
            }
            inner.pending.retain(|p| !p.response.is_canceled());
            if inner
                .pending
                .iter()
                .any(|p| request.matches_request(&p.request))
            {
                return Err("Request already in progress".into());
            }
            inner.pending.push(Pending {
                request: request.clone(),
                response,
            });
            inner.device.clone()
        };
        let result = future::or(
            async move {
                let data = js_sys::Uint8Array::from(&request.as_ref()[1..]);
                JsFuture::from(device.send_report(REPORT_ID_LONG, &data)).await?;
                let reply = receiver
                    .await
                    .map_err(|_| JsValue::from_str("Device closed"))?;
                reply
                    .check_error()
                    .map_err(|err| JsValue::from_str(&err.to_string()))?;
                Ok(reply)
            },
            async {
                TimeoutFuture::new(2000).await;
                Err(JsValue::from_str("HID++ request timed out"))
            },
        )
        .await;
        self.inner
            .borrow_mut()
            .pending
            .retain(|p| !p.response.is_canceled());
        result
    }
}

impl Drop for WasmDevice {
    fn drop(&mut self) {
        self.detach();
    }
}
