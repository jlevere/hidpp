mod transport;
mod webhid;
use transport::Pending;

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::rc::Rc;

use wasm_bindgen::prelude::*;
use wasm_bindgen_futures::JsFuture;

use hidpp::features::{
    adjustable_dpi, change_host, device_name, feature_set, root, smart_shift, unified_battery,
};
use hidpp::report::REPORT_ID_LONG;
use hidpp::types::{DeviceIndex, FeatureId, FeatureIndex, SoftwareId};

const LOGITECH_VID: u16 = 0x046D;
const HIDPP_USAGE_PAGE: u16 = 0xFF43;
const HIDPP_USAGE: u16 = 0x0202;

/// Internal device state.
struct Inner {
    device: webhid::HidDevice,
    pending: Vec<Pending>,
    protocol: (u8, u8),
    closed: bool,
    sw_id: SoftwareId,
    device_index: DeviceIndex,
    features: BTreeMap<FeatureId, FeatureIndex>,
    name: String,
    notification_callback: Option<js_sys::Function>,
}

/// Reverse lookup: FeatureIndex → FeatureId.
fn reverse_feature_lookup(
    features: &BTreeMap<FeatureId, FeatureIndex>,
    idx: FeatureIndex,
) -> Option<FeatureId> {
    features.iter().find(|(_, v)| **v == idx).map(|(k, _)| *k)
}

/// A connected HID++ device in the browser via WebHID.
#[wasm_bindgen]
pub struct WasmDevice {
    inner: Rc<RefCell<Inner>>,
    input_callback: Closure<dyn FnMut(JsValue)>,
}

#[wasm_bindgen]
impl WasmDevice {
    /// Check if WebHID is available in this browser.
    #[wasm_bindgen(js_name = isSupported)]
    pub fn is_supported() -> bool {
        webhid::get_hid().is_some()
    }

    /// Get the full device catalog for demo/browse mode.
    /// Returns the raw JSON string of all 170 devices.
    /// Parsed on the JS side for flexibility.
    #[wasm_bindgen(js_name = getDeviceCatalog)]
    pub fn get_device_catalog() -> String {
        hidpp_core::profile::DB_JSON.to_string()
    }

    /// Connect to an already-granted device (no picker dialog).
    ///
    /// Uses `navigator.hid.getDevices()` which returns previously-authorized devices.
    /// Returns null if no device is available — caller should fall back to `connect()`.
    #[wasm_bindgen(js_name = connectGranted)]
    pub async fn connect_granted() -> Result<Option<WasmDevice>, JsValue> {
        let hid = webhid::get_hid().ok_or_else(|| JsValue::from_str("WebHID not available"))?;

        let devices_js = JsFuture::from(hid.get_devices()).await?;
        let devices: js_sys::Array = devices_js.into();

        // Find first Logitech HID++ device.
        let mut target: Option<webhid::HidDevice> = None;
        for i in 0..devices.length() {
            let dev: webhid::HidDevice = devices.get(i).unchecked_into();
            if dev.vendor_id() == LOGITECH_VID {
                target = Some(dev);
                break;
            }
        }

        let Some(hid_device) = target else {
            return Ok(None);
        };

        let device = Self::setup_device(hid_device).await?;
        Ok(Some(device))
    }

    /// Request and connect to a Logitech HID++ device.
    ///
    /// Shows the browser's device picker dialog. User must grant permission.
    pub async fn connect() -> Result<WasmDevice, JsValue> {
        let hid = webhid::get_hid()
            .ok_or_else(|| JsValue::from_str("WebHID not available in this browser"))?;

        // Build request filter for Logitech HID++ devices.
        let filter = js_sys::Object::new();
        js_sys::Reflect::set(&filter, &"vendorId".into(), &LOGITECH_VID.into())?;
        js_sys::Reflect::set(&filter, &"usagePage".into(), &HIDPP_USAGE_PAGE.into())?;
        js_sys::Reflect::set(&filter, &"usage".into(), &HIDPP_USAGE.into())?;

        let filters = js_sys::Array::new();
        filters.push(&filter);

        let options = js_sys::Object::new();
        js_sys::Reflect::set(&options, &"filters".into(), &filters)?;

        // Request device — browser shows picker.
        let devices_js = JsFuture::from(hid.request_device(&options.into())).await?;
        let devices: js_sys::Array = devices_js.into();

        if devices.length() == 0 {
            return Err(JsValue::from_str("No device selected"));
        }

        let hid_device: webhid::HidDevice = devices.get(0).unchecked_into();
        Self::setup_device(hid_device).await
    }

    /// Internal: set up a device (open, register callback, discover features).
    async fn setup_device(hid_device: webhid::HidDevice) -> Result<WasmDevice, JsValue> {
        if !hid_device.opened() {
            JsFuture::from(hid_device.open()).await?;
        }

        let sw_id = SoftwareId::DEFAULT;
        let device_index = DeviceIndex::BLE_DIRECT;

        let inner = Rc::new(RefCell::new(Inner {
            device: hid_device,
            pending: Vec::new(),
            protocol: (0, 0),
            closed: false,
            sw_id,
            device_index,
            features: BTreeMap::new(),
            name: String::new(),
            notification_callback: None,
        }));

        let input_callback = transport::listen(&inner);
        let mut device = WasmDevice {
            inner,
            input_callback,
        };
        if let Err(error) = device.discover_features().await {
            let _ = device.close().await;
            return Err(error);
        }
        Ok(device)
    }

    pub async fn close(&self) -> Result<(), JsValue> {
        if self.detach() {
            let closing = self.inner.borrow().device.close();
            JsFuture::from(closing).await?;
        }
        Ok(())
    }

    /// Discover all features on the device.
    async fn discover_features(&mut self) -> Result<(), JsValue> {
        let (device_index, sw_id) = {
            let inner = self.inner.borrow();
            (inner.device_index, inner.sw_id)
        };

        // Ping.
        let ping = root::encode_ping(device_index, sw_id);
        let reply = self.request_report(&ping).await?;
        let protocol = root::decode_ping(&reply).map_err(|e| JsValue::from_str(&e.to_string()))?;
        self.inner.borrow_mut().protocol = protocol;

        // Find FeatureSet.
        let fs_req = root::encode_get_feature(device_index, hidpp::feature_id::FEATURE_SET, sw_id);
        let fs_resp = self.request_report(&fs_req).await?;
        let (fs_index, _) = root::decode_get_feature(&fs_resp)
            .map_err(|e| JsValue::from_str(&format!("decode error: {e}")))?;

        if fs_index == FeatureIndex(0x00) {
            return Ok(());
        }

        // Get count.
        let count_req = feature_set::encode_get_count(device_index, fs_index, sw_id);
        let count_resp = self.request_report(&count_req).await?;
        let count = feature_set::decode_get_count(&count_resp)
            .map_err(|e| JsValue::from_str(&format!("decode error: {e}")))?;

        // Enumerate.
        let mut features = BTreeMap::new();
        features.insert(hidpp::feature_id::ROOT, FeatureIndex::ROOT);

        for i in 1..=count {
            let req = feature_set::encode_get_feature_id(device_index, fs_index, i, sw_id);
            let resp = self.request_report(&req).await?;
            let info = feature_set::decode_get_feature_id(&resp)
                .map_err(|e| JsValue::from_str(&format!("decode error: {e}")))?;
            features.insert(info.feature_id, FeatureIndex(i));
        }

        // Read device name.
        let name = self.read_name(&features, device_index, sw_id).await;

        {
            let mut inner = self.inner.borrow_mut();
            inner.features = features;
            inner.name = name;
        }

        Ok(())
    }

    async fn read_name(
        &self,
        features: &BTreeMap<FeatureId, FeatureIndex>,
        device_index: DeviceIndex,
        sw_id: SoftwareId,
    ) -> String {
        let Some(&idx) = features.get(&hidpp::feature_id::DEVICE_NAME_TYPE) else {
            return "Unknown".into();
        };

        let len_req = device_name::encode_get_name_length(device_index, idx, sw_id);
        let Ok(len_resp) = self.request_report(&len_req).await else {
            return "Unknown".into();
        };
        let Ok(name_len) = device_name::decode_get_name_length(&len_resp) else {
            return "Unknown".into();
        };

        let mut name_bytes = Vec::with_capacity(name_len as usize);
        let mut offset = 0u8;
        while name_bytes.len() < name_len as usize {
            let chunk_req = device_name::encode_get_name_chunk(device_index, idx, sw_id, offset);
            let Ok(chunk_resp) = self.request_report(&chunk_req).await else {
                break;
            };
            let chunk = device_name::decode_get_name_chunk(&chunk_resp);
            let remaining = name_len as usize - name_bytes.len();
            let take = remaining.min(chunk.len());
            name_bytes.extend_from_slice(&chunk[..take]);
            offset = name_bytes.len() as u8;
        }

        String::from_utf8(name_bytes).unwrap_or_else(|_| "Unknown".into())
    }

    fn feature_index(&self, feature_id: FeatureId) -> Result<FeatureIndex, JsValue> {
        let inner = self.inner.borrow();
        inner
            .features
            .get(&feature_id)
            .copied()
            .ok_or_else(|| JsValue::from_str(&format!("Feature {} not supported", feature_id)))
    }

    // --- Public JS API ---

    /// Device name as reported by the device.
    #[wasm_bindgen(getter)]
    pub fn name(&self) -> String {
        self.inner.borrow().name.clone()
    }

    /// Number of discovered features.
    #[wasm_bindgen(getter, js_name = featureCount)]
    pub fn feature_count(&self) -> usize {
        self.inner.borrow().features.len()
    }

    /// Get all features as a JSON array of `{id, index, name}`.
    #[wasm_bindgen(js_name = getFeatures)]
    pub fn get_features(&self) -> JsValue {
        let inner = self.inner.borrow();
        let arr = js_sys::Array::new();
        for (id, idx) in &inner.features {
            let name = hidpp::feature_id::feature_name(*id).unwrap_or("Unknown");
            let obj = js_sys::Object::new();
            let _ = js_sys::Reflect::set(&obj, &"id".into(), &format!("0x{:04X}", id.0).into());
            let _ = js_sys::Reflect::set(&obj, &"index".into(), &idx.0.into());
            let _ = js_sys::Reflect::set(&obj, &"name".into(), &name.into());
            arr.push(&obj);
        }
        arr.into()
    }

    /// Read battery status. Returns `{percentage, level, charging}`.
    #[wasm_bindgen(js_name = getBattery)]
    pub async fn get_battery(&self) -> Result<JsValue, JsValue> {
        let (di, sw, idx) = self.ctx(hidpp::feature_id::UNIFIED_BATTERY)?;
        let req = unified_battery::encode_get_status(di, idx, sw);
        let resp = self.request_report(&req).await?;
        let status = unified_battery::decode_get_status(&resp)
            .map_err(|e| JsValue::from_str(&format!("{e}")))?;
        let obj = js_sys::Object::new();
        js_sys::Reflect::set(&obj, &"percentage".into(), &status.percentage.into())?;
        js_sys::Reflect::set(&obj, &"level".into(), &format!("{:?}", status.level).into())?;
        js_sys::Reflect::set(
            &obj,
            &"charging".into(),
            &format!("{:?}", status.charging).into(),
        )?;
        js_sys::Reflect::set(&obj, &"externalPower".into(), &status.external_power.into())?;
        Ok(obj.into())
    }

    /// Read current DPI.
    #[wasm_bindgen(js_name = getDpi)]
    pub async fn get_dpi(&self) -> Result<u16, JsValue> {
        let (di, sw, idx) = self.ctx(hidpp::feature_id::ADJUSTABLE_DPI)?;
        let req = adjustable_dpi::encode_get_dpi(di, idx, 0, sw);
        let resp = self.request_report(&req).await?;
        adjustable_dpi::decode_get_dpi(&resp).map_err(|e| JsValue::from_str(&format!("{e}")))
    }

    /// Set DPI. Returns the applied value.
    #[wasm_bindgen(js_name = setDpi)]
    pub async fn set_dpi(&self, dpi: u16) -> Result<u16, JsValue> {
        let (di, sw, idx) = self.ctx(hidpp::feature_id::ADJUSTABLE_DPI)?;
        let req = adjustable_dpi::encode_set_dpi(di, idx, 0, dpi, sw);
        let resp = self.request_report(&req).await?;
        adjustable_dpi::decode_set_dpi(&resp).map_err(|e| JsValue::from_str(&format!("{e}")))
    }

    /// Read SmartShift state. Returns `{mode, autoDisengage, torque}`.
    #[wasm_bindgen(js_name = getSmartShift)]
    pub async fn get_smart_shift(&self) -> Result<JsValue, JsValue> {
        let state = self.read_smart_shift().await?;
        let obj = js_sys::Object::new();
        js_sys::Reflect::set(&obj, &"mode".into(), &format!("{:?}", state.mode).into())?;
        js_sys::Reflect::set(&obj, &"autoDisengage".into(), &state.auto_disengage.into())?;
        js_sys::Reflect::set(&obj, &"torque".into(), &state.tunable_torque.into())?;
        Ok(obj.into())
    }

    async fn read_smart_shift(&self) -> Result<smart_shift::SmartShiftState, JsValue> {
        let idx = self.smart_shift_index()?;
        let enhanced = self.has_enhanced_smart_shift();
        let req = {
            let inner = self.inner.borrow();
            if enhanced {
                smart_shift::encode_get_mode_v1(inner.device_index, idx, inner.sw_id)
            } else {
                smart_shift::encode_get_mode_v0(inner.device_index, idx, inner.sw_id)
            }
        };
        let resp = self.request_report(&req).await?;
        smart_shift::decode_get_mode(&resp).map_err(|e| JsValue::from_str(&e.to_string()))
    }

    /// Set SmartShift mode. `mode` is "ratchet" or "freespin".
    #[wasm_bindgen(js_name = setSmartShift)]
    pub async fn set_smart_shift(
        &self,
        mode: &str,
        auto_disengage: u8,
        torque: u8,
    ) -> Result<JsValue, JsValue> {
        let idx = self.smart_shift_index()?;
        let enhanced = self.has_enhanced_smart_shift();
        let wheel_mode = match mode {
            "freespin" | "free" => smart_shift::WheelMode::FreeScroll,
            _ => smart_shift::WheelMode::Ratchet,
        };
        let state = smart_shift::SmartShiftState {
            mode: wheel_mode,
            auto_disengage,
            tunable_torque: torque,
        };
        let req = {
            let inner = self.inner.borrow();
            if enhanced {
                smart_shift::encode_set_mode_v1(inner.device_index, idx, inner.sw_id, &state)
            } else {
                smart_shift::encode_set_mode_v0(inner.device_index, idx, inner.sw_id, &state)
            }
        };
        let resp = self.request_report(&req).await?;
        let applied =
            smart_shift::decode_set_mode(&resp).map_err(|e| JsValue::from_str(&format!("{e}")))?;
        let obj = js_sys::Object::new();
        js_sys::Reflect::set(&obj, &"mode".into(), &format!("{:?}", applied.mode).into())?;
        js_sys::Reflect::set(
            &obj,
            &"autoDisengage".into(),
            &applied.auto_disengage.into(),
        )?;
        js_sys::Reflect::set(&obj, &"torque".into(), &applied.tunable_torque.into())?;
        Ok(obj.into())
    }

    /// Read host info. Returns `{currentHost, numHosts}`.
    #[wasm_bindgen(js_name = getHostInfo)]
    pub async fn get_host_info(&self) -> Result<JsValue, JsValue> {
        let (di, sw, idx) = self.ctx(hidpp::feature_id::CHANGE_HOST)?;
        let req = change_host::encode_get_host_info(di, idx, sw);
        let resp = self.request_report(&req).await?;
        let info = change_host::decode_get_host_info(&resp)
            .map_err(|e| JsValue::from_str(&format!("{e}")))?;
        let obj = js_sys::Object::new();
        js_sys::Reflect::set(&obj, &"currentHost".into(), &info.current_host.into())?;
        js_sys::Reflect::set(&obj, &"numHosts".into(), &info.num_hosts.into())?;
        Ok(obj.into())
    }

    /// Read firmware info. Returns array of `{type, name, versionMajor, versionMinor, build}`.
    #[wasm_bindgen(js_name = getFirmware)]
    pub async fn get_firmware(&self) -> Result<JsValue, JsValue> {
        let (di, sw, idx) = self.ctx(hidpp::feature_id::FIRMWARE_INFO)?;

        let count_req = hidpp::features::firmware_info::encode_get_entity_count(di, idx, sw);
        let count_resp = self.request_report(&count_req).await?;
        let count = hidpp::features::firmware_info::decode_get_entity_count(&count_resp)
            .map_err(|e| JsValue::from_str(&format!("{e}")))?;

        let arr = js_sys::Array::new();
        for i in 0..count {
            let req = hidpp::features::firmware_info::encode_get_fw_info(di, idx, i, sw);
            let resp = self.request_report(&req).await?;
            let info = hidpp::features::firmware_info::decode_get_fw_info(&resp)
                .map_err(|e| JsValue::from_str(&format!("{e}")))?;
            let obj = js_sys::Object::new();
            js_sys::Reflect::set(
                &obj,
                &"type".into(),
                &format!("{:?}", info.entity_type).into(),
            )?;
            js_sys::Reflect::set(&obj, &"name".into(), &info.name.into())?;
            js_sys::Reflect::set(&obj, &"versionMajor".into(), &info.version_major.into())?;
            js_sys::Reflect::set(&obj, &"versionMinor".into(), &info.version_minor.into())?;
            js_sys::Reflect::set(&obj, &"build".into(), &info.build.into())?;
            arr.push(&obj);
        }
        Ok(arr.into())
    }

    /// Read remappable buttons. Returns array of `{cid, tid, flags, divertable}`.
    #[wasm_bindgen(js_name = getButtons)]
    pub async fn get_buttons(&self) -> Result<JsValue, JsValue> {
        let (di, sw, idx) = self.ctx(hidpp::feature_id::SPECIAL_KEYS_V4)?;

        let count_req = hidpp::features::special_keys::encode_get_count(di, idx, sw);
        let count_resp = self.request_report(&count_req).await?;
        let count = hidpp::features::special_keys::decode_get_count(&count_resp)
            .map_err(|e| JsValue::from_str(&format!("{e}")))?;

        let arr = js_sys::Array::new();
        for i in 0..count {
            let req = hidpp::features::special_keys::encode_get_ctrl_id_info(di, idx, i, sw);
            let resp = self.request_report(&req).await?;
            let info = hidpp::features::special_keys::decode_get_ctrl_id_info(&resp)
                .map_err(|e| JsValue::from_str(&format!("{e}")))?;
            let obj = js_sys::Object::new();
            js_sys::Reflect::set(&obj, &"cid".into(), &info.cid.0.into())?;
            js_sys::Reflect::set(&obj, &"tid".into(), &info.tid.0.into())?;
            js_sys::Reflect::set(&obj, &"flags".into(), &info.flags.into())?;
            js_sys::Reflect::set(&obj, &"divertable".into(), &info.is_divertable().into())?;
            js_sys::Reflect::set(&obj, &"position".into(), &info.position.into())?;
            arr.push(&obj);
        }
        Ok(arr.into())
    }

    // --- HiResWheel ---

    /// Read HiResWheel mode. Returns `{highResolution, inverted, diverted}`.
    #[wasm_bindgen(js_name = getHiResWheel)]
    pub async fn get_hires_wheel(&self) -> Result<JsValue, JsValue> {
        let (di, sw, idx) = self.ctx(hidpp::feature_id::HIRES_WHEEL)?;
        let req = hidpp::features::hires_wheel::encode_get_mode(di, idx, sw);
        let resp = self.request_report(&req).await?;
        let mode = hidpp::features::hires_wheel::decode_get_mode(&resp)
            .map_err(|e| JsValue::from_str(&format!("{e}")))?;
        let obj = js_sys::Object::new();
        js_sys::Reflect::set(&obj, &"highResolution".into(), &mode.high_resolution.into())?;
        js_sys::Reflect::set(&obj, &"inverted".into(), &mode.inverted.into())?;
        js_sys::Reflect::set(&obj, &"diverted".into(), &mode.diverted.into())?;
        Ok(obj.into())
    }

    /// Set HiResWheel mode.
    #[wasm_bindgen(js_name = setHiResWheel)]
    pub async fn set_hires_wheel(
        &self,
        high_resolution: bool,
        inverted: bool,
    ) -> Result<JsValue, JsValue> {
        let (di, sw, idx) = self.ctx(hidpp::feature_id::HIRES_WHEEL)?;
        // Read current to preserve other fields.
        let get_req = hidpp::features::hires_wheel::encode_get_mode(di, idx, sw);
        let get_resp = self.request_report(&get_req).await?;
        let mut mode = hidpp::features::hires_wheel::decode_get_mode(&get_resp)
            .map_err(|e| JsValue::from_str(&format!("{e}")))?;
        mode.high_resolution = high_resolution;
        mode.inverted = inverted;
        let req = hidpp::features::hires_wheel::encode_set_mode(di, idx, sw, &mode);
        let resp = self.request_report(&req).await?;
        let applied = hidpp::features::hires_wheel::decode_set_mode(&resp)
            .map_err(|e| JsValue::from_str(&format!("{e}")))?;
        let obj = js_sys::Object::new();
        js_sys::Reflect::set(
            &obj,
            &"highResolution".into(),
            &applied.high_resolution.into(),
        )?;
        js_sys::Reflect::set(&obj, &"inverted".into(), &applied.inverted.into())?;
        Ok(obj.into())
    }

    // --- Thumbwheel ---

    /// Read thumbwheel status. Returns `{mode, inverted, diverted}`.
    #[wasm_bindgen(js_name = getThumbwheel)]
    pub async fn get_thumbwheel(&self) -> Result<JsValue, JsValue> {
        let (di, sw, idx) = self.ctx(hidpp::feature_id::THUMBWHEEL)?;
        let req = hidpp::features::thumbwheel::encode_get_status(di, idx, sw);
        let resp = self.request_report(&req).await?;
        let status = hidpp::features::thumbwheel::decode_get_status(&resp)
            .map_err(|e| JsValue::from_str(&format!("{e}")))?;
        let obj = js_sys::Object::new();
        js_sys::Reflect::set(
            &obj,
            &"mode".into(),
            &format!("{:?}", status.reporting_mode).into(),
        )?;
        js_sys::Reflect::set(&obj, &"inverted".into(), &status.inverted.into())?;
        js_sys::Reflect::set(&obj, &"diverted".into(), &status.diverted.into())?;
        Ok(obj.into())
    }

    /// Set thumbwheel reporting mode. mode: 0=native, 1=diverted. invert: bool.
    #[wasm_bindgen(js_name = setThumbwheel)]
    pub async fn set_thumbwheel(&self, diverted: bool, inverted: bool) -> Result<JsValue, JsValue> {
        let (di, sw, idx) = self.ctx(hidpp::feature_id::THUMBWHEEL)?;
        let mode = if diverted {
            hidpp::features::thumbwheel::ReportingMode::Diverted
        } else {
            hidpp::features::thumbwheel::ReportingMode::Native
        };
        let req = hidpp::features::thumbwheel::encode_set_reporting(di, idx, sw, mode, inverted);
        let resp = self.request_report(&req).await?;
        let status = hidpp::features::thumbwheel::decode_set_reporting(&resp)
            .map_err(|e| JsValue::from_str(&format!("{e}")))?;
        let obj = js_sys::Object::new();
        js_sys::Reflect::set(
            &obj,
            &"mode".into(),
            &format!("{:?}", status.reporting_mode).into(),
        )?;
        js_sys::Reflect::set(&obj, &"inverted".into(), &status.inverted.into())?;
        js_sys::Reflect::set(&obj, &"diverted".into(), &status.diverted.into())?;
        Ok(obj.into())
    }

    // --- FriendlyName ---

    /// Read BT friendly name.
    #[wasm_bindgen(js_name = getFriendlyName)]
    pub async fn get_friendly_name(&self) -> Result<String, JsValue> {
        let (di, sw, idx) = self.ctx(hidpp::feature_id::DEVICE_FRIENDLY_NAME)?;
        let len_req = hidpp::features::friendly_name::encode_get_name_len(di, idx, sw);
        let len_resp = self.request_report(&len_req).await?;
        let lengths = hidpp::features::friendly_name::decode_get_name_len(&len_resp)
            .map_err(|e| JsValue::from_str(&format!("{e}")))?;

        let mut name_bytes = Vec::with_capacity(lengths.name_len as usize);
        let mut offset = 0u8;
        while name_bytes.len() < lengths.name_len as usize {
            let req = hidpp::features::friendly_name::encode_get_name(di, idx, offset, sw);
            let resp = self.request_report(&req).await?;
            let chunk = hidpp::features::friendly_name::decode_get_name_chunk(&resp);
            let remaining = lengths.name_len as usize - name_bytes.len();
            let take = remaining.min(chunk.len());
            name_bytes.extend_from_slice(&chunk[..take]);
            offset = name_bytes.len() as u8;
        }
        Ok(String::from_utf8(name_bytes).unwrap_or_else(|_| "?".into()))
    }

    // --- HostOsVersion ---

    /// Read OS version for a host slot. Returns `{osType, major, minor}`.
    #[wasm_bindgen(js_name = getHostOsVersion)]
    pub async fn get_host_os_version(&self, host_index: u8) -> Result<JsValue, JsValue> {
        let (di, sw, idx) = self.ctx(hidpp::feature_id::HOSTS_INFOS)?;
        let req = hidpp::features::hosts_info::encode_get_host_os_version(di, idx, host_index, sw);
        let resp = self.request_report(&req).await?;
        let os = hidpp::features::hosts_info::decode_get_host_os_version(&resp)
            .map_err(|e| JsValue::from_str(&format!("{e}")))?;
        let obj = js_sys::Object::new();
        js_sys::Reflect::set(&obj, &"osType".into(), &format!("{:?}", os.os_type).into())?;
        js_sys::Reflect::set(&obj, &"major".into(), &os.version_major.into())?;
        js_sys::Reflect::set(&obj, &"minor".into(), &os.version_minor.into())?;
        Ok(obj.into())
    }

    /// Read the hostname for a host slot.
    /// Uses function 3 of HostsInfos (GetHostFriendlyName).
    #[wasm_bindgen(js_name = getHostName)]
    pub async fn get_host_name(&self, host_index: u8) -> Result<String, JsValue> {
        let (di, sw, idx) = self.ctx(hidpp::feature_id::HOSTS_INFOS)?;
        let req = hidpp::report::LongReport::request(
            di,
            idx,
            hidpp::types::FunctionId(3),
            sw,
            &[host_index, 0],
        );
        let resp = self.request_report(&req).await?;
        let params = resp.params();
        let name_bytes: Vec<u8> = params[2..]
            .iter()
            .copied()
            .take_while(|&b| b != 0)
            .collect();
        Ok(String::from_utf8(name_bytes).unwrap_or_default())
    }

    /// Set the hostname for the current host slot.
    /// Uses function 4 of HostsInfos (SetHostFriendlyName).
    #[wasm_bindgen(js_name = setHostName)]
    pub async fn set_host_name(&self, host_index: u8, name: &str) -> Result<(), JsValue> {
        let (di, sw, idx) = self.ctx(hidpp::feature_id::HOSTS_INFOS)?;
        // Max 12 name bytes per write (14 byte payload - 2 byte header).
        let name_bytes = name.as_bytes();
        let chunk = &name_bytes[..name_bytes.len().min(12)];
        let mut params = vec![host_index, 0]; // hostIndex, charOffset=0
        params.extend_from_slice(chunk);
        let req =
            hidpp::report::LongReport::request(di, idx, hidpp::types::FunctionId(4), sw, &params);
        self.request_report(&req).await?;
        Ok(())
    }

    // --- Config Export/Import ---

    /// Export device config as TOML string.
    #[wasm_bindgen(js_name = exportConfig)]
    pub async fn export_config(&self) -> Result<String, JsValue> {
        use hidpp_core::config::{DeviceConfig, DeviceSection, DpiSection};

        let device = {
            let inner = self.inner.borrow();
            let (major, minor) = inner.protocol;
            DeviceSection {
                name: inner.name.clone(),
                pid: format!("{:04X}", inner.device.product_id()),
                protocol: format!("{major}.{minor}"),
                device_type: None,
            }
        };
        let dpi = if self
            .feature_index(hidpp::feature_id::ADJUSTABLE_DPI)
            .is_ok()
        {
            Some(DpiSection {
                value: self.get_dpi().await?,
            })
        } else {
            None
        };
        let smartshift = if self.smart_shift_index().is_ok() {
            Some(self.read_smart_shift().await?.into())
        } else {
            None
        };
        DeviceConfig {
            device,
            dpi,
            smartshift,
            wheel: None,
            thumbwheel: None,
            host: None,
        }
        .to_toml()
        .map_err(|e| JsValue::from_str(&e.to_string()))
    }

    // --- Supported features query ---

    /// Check which feature categories this device supports. Returns `{dpi, scroll, buttons, host, ...}`.
    #[wasm_bindgen(js_name = getSupportedSections)]
    pub fn get_supported_sections(&self) -> JsValue {
        let inner = self.inner.borrow();
        let f = &inner.features;
        let obj = js_sys::Object::new();
        let _ = js_sys::Reflect::set(
            &obj,
            &"dpi".into(),
            &f.contains_key(&hidpp::feature_id::ADJUSTABLE_DPI).into(),
        );
        let _ = js_sys::Reflect::set(
            &obj,
            &"scroll".into(),
            &(f.contains_key(&hidpp::feature_id::SMART_SHIFT)
                || f.contains_key(&hidpp::feature_id::SMART_SHIFT_TUNABLE_TORQUE)
                || f.contains_key(&hidpp::feature_id::HIRES_WHEEL))
            .into(),
        );
        let _ = js_sys::Reflect::set(
            &obj,
            &"buttons".into(),
            &f.contains_key(&hidpp::feature_id::SPECIAL_KEYS_V4).into(),
        );
        let _ = js_sys::Reflect::set(
            &obj,
            &"host".into(),
            &f.contains_key(&hidpp::feature_id::CHANGE_HOST).into(),
        );
        let _ = js_sys::Reflect::set(
            &obj,
            &"battery".into(),
            &f.contains_key(&hidpp::feature_id::UNIFIED_BATTERY).into(),
        );
        let _ = js_sys::Reflect::set(
            &obj,
            &"thumbwheel".into(),
            &f.contains_key(&hidpp::feature_id::THUMBWHEEL).into(),
        );
        let _ = js_sys::Reflect::set(
            &obj,
            &"firmware".into(),
            &f.contains_key(&hidpp::feature_id::FIRMWARE_INFO).into(),
        );
        let _ = js_sys::Reflect::set(
            &obj,
            &"friendlyName".into(),
            &f.contains_key(&hidpp::feature_id::DEVICE_FRIENDLY_NAME)
                .into(),
        );
        let _ = js_sys::Reflect::set(
            &obj,
            &"hostsInfo".into(),
            &f.contains_key(&hidpp::feature_id::HOSTS_INFOS).into(),
        );
        obj.into()
    }

    // --- Button reporting ---

    /// Get current reporting state for a button. Returns `{cid, flags, diverted, remappedCid}`.
    #[wasm_bindgen(js_name = getButtonReporting)]
    pub async fn get_button_reporting(&self, cid: u16) -> Result<JsValue, JsValue> {
        let (di, sw, idx) = self.ctx(hidpp::feature_id::SPECIAL_KEYS_V4)?;
        let req = hidpp::features::special_keys::encode_get_ctrl_id_reporting(
            di,
            idx,
            hidpp::types::ControlId(cid),
            sw,
        );
        let resp = self.request_report(&req).await?;
        let r = hidpp::features::special_keys::decode_get_ctrl_id_reporting(&resp)
            .map_err(|e| JsValue::from_str(&format!("{e}")))?;
        let obj = js_sys::Object::new();
        js_sys::Reflect::set(&obj, &"cid".into(), &r.cid.0.into())?;
        js_sys::Reflect::set(&obj, &"flags".into(), &r.flags.into())?;
        js_sys::Reflect::set(&obj, &"diverted".into(), &r.is_diverted().into())?;
        js_sys::Reflect::set(&obj, &"remappedCid".into(), &r.remapped_cid.0.into())?;
        Ok(obj.into())
    }

    /// Set button reporting. `flags`: bit0=divert, bit2=persist, bit4=rawXY, each followed by its validity bit.
    #[wasm_bindgen(js_name = setButtonReporting)]
    pub async fn set_button_reporting(
        &self,
        cid: u16,
        flags: u8,
        remapped_cid: u16,
    ) -> Result<JsValue, JsValue> {
        let (di, sw, idx) = self.ctx(hidpp::feature_id::SPECIAL_KEYS_V4)?;
        let req = hidpp::features::special_keys::encode_set_ctrl_id_reporting(
            di,
            idx,
            sw,
            hidpp::types::ControlId(cid),
            flags,
            hidpp::types::ControlId(remapped_cid),
            0,
        );
        let resp = self.request_report(&req).await?;
        let r = hidpp::features::special_keys::decode_set_ctrl_id_reporting(&resp)
            .map_err(|e| JsValue::from_str(&format!("{e}")))?;
        let obj = js_sys::Object::new();
        js_sys::Reflect::set(&obj, &"cid".into(), &r.cid.0.into())?;
        js_sys::Reflect::set(&obj, &"flags".into(), &r.flags.into())?;
        js_sys::Reflect::set(&obj, &"diverted".into(), &r.is_diverted().into())?;
        js_sys::Reflect::set(&obj, &"remappedCid".into(), &r.remapped_cid.0.into())?;
        Ok(obj.into())
    }

    // --- Switch Host ---

    /// Switch to a different Easy-Switch host slot. WARNING: disconnects the device.
    #[wasm_bindgen(js_name = switchHost)]
    pub async fn switch_host(&self, host_index: u8) -> Result<(), JsValue> {
        let (di, sw, idx) = self.ctx(hidpp::feature_id::CHANGE_HOST)?;
        let req = hidpp::features::change_host::encode_set_current_host(di, idx, sw, host_index);
        // Don't wait for response — device disconnects.
        let send_promise = {
            let inner = self.inner.borrow();
            inner.device.send_report(
                REPORT_ID_LONG,
                &js_sys::Uint8Array::from(&req.as_ref()[1..]),
            )
        };
        JsFuture::from(send_promise).await?;
        Ok(())
    }

    /// Register a callback for unsolicited HID++ notifications.
    ///
    /// The callback receives objects like:
    /// `{ featureIndex: u8, featureId: u16, functionId: u8, params: Uint8Array }`
    ///
    /// Notifications are sent by the device for diverted buttons, diverted
    /// scroll wheels, battery changes, wireless status, etc.
    #[wasm_bindgen(js_name = setNotificationCallback)]
    pub fn set_notification_callback(&self, callback: js_sys::Function) {
        self.inner.borrow_mut().notification_callback = Some(callback);
    }

    /// Helper to get device context for a feature.
    fn ctx(
        &self,
        feature_id: FeatureId,
    ) -> Result<(DeviceIndex, SoftwareId, FeatureIndex), JsValue> {
        let idx = self.feature_index(feature_id)?;
        let inner = self.inner.borrow();
        Ok((inner.device_index, inner.sw_id, idx))
    }

    /// Check if device has 0x2111 (enhanced SmartShift) vs 0x2110 (legacy).
    fn has_enhanced_smart_shift(&self) -> bool {
        let inner = self.inner.borrow();
        inner
            .features
            .contains_key(&hidpp::feature_id::SMART_SHIFT_TUNABLE_TORQUE)
    }

    /// Get SmartShift feature index (tries 0x2111 then 0x2110).
    fn smart_shift_index(&self) -> Result<FeatureIndex, JsValue> {
        self.feature_index(hidpp::feature_id::SMART_SHIFT_TUNABLE_TORQUE)
            .or_else(|_| self.feature_index(hidpp::feature_id::SMART_SHIFT))
    }
}
