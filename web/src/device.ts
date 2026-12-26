import init, { WasmDevice } from "hidpp-web";
import type {
  Firmware,
  Control,
  BatteryStatus,
  SmartShiftState,
  HostInfo,
  Feature,
  HidppNotification,
} from "./types";
import { log, logError } from "./log";

let initialization: Promise<unknown> | undefined;

export async function ensureInit(): Promise<void> {
  initialization ??= init().catch((error: unknown) => {
    initialization = undefined;
    throw error;
  });
  await initialization;
}

export function isSupported(): boolean {
  try {
    const supported = typeof navigator !== "undefined" && "hid" in navigator;
    log(`WebHID supported: ${supported}`);
    return supported;
  } catch {
    return false;
  }
}

export async function connect(): Promise<Device> {
  await ensureInit();
  if (!WasmDevice.isSupported()) {
    throw new Error("WebHID not available. Use Chrome or Edge.");
  }
  log("Requesting device (browser picker)...");
  try {
    const raw = await WasmDevice.connect();
    log(`Connected: ${raw.name} (${raw.featureCount} features)`);
    return new Device(raw);
  } catch (e) {
    const msg = e instanceof Error ? e.message : String(e);
    logError(`connect failed: ${msg}`);
    throw e;
  }
}

export class Device {
  readonly #raw: WasmDevice;

  constructor(raw: WasmDevice) {
    this.#raw = raw;
  }

  async close(): Promise<void> {
    await this.#raw.close();
  }

  get name(): string {
    return this.#raw.name;
  }

  get featureCount(): number {
    return this.#raw.featureCount;
  }

  getFeatures(): Feature[] {
    const features = this.#raw.getFeatures() as Feature[];
    log(`getFeatures: ${features.length} features`);
    return features;
  }

  async getBattery(): Promise<BatteryStatus> {
    log("getBattery...");
    const result = (await this.#raw.getBattery()) as BatteryStatus;
    log(`getBattery: ${result.percentage}% ${result.level} ${result.charging}`);
    return result;
  }

  async getDpi(): Promise<number> {
    log("getDpi...");
    const dpi = await this.#raw.getDpi();
    log(`getDpi: ${dpi}`);
    return dpi;
  }

  async setDpi(dpi: number): Promise<number> {
    log(`setDpi(${dpi})...`);
    const applied = await this.#raw.setDpi(dpi);
    log(`setDpi: applied ${applied}`);
    return applied;
  }

  async getSmartShift(): Promise<SmartShiftState> {
    log("getSmartShift...");
    const state = (await this.#raw.getSmartShift()) as SmartShiftState;
    log(`getSmartShift: ${state.mode} disengage=${state.autoDisengage} torque=${state.torque}`);
    return state;
  }

  async setSmartShift(
    mode: string,
    autoDisengage: number,
    torque: number,
  ): Promise<SmartShiftState> {
    log(`setSmartShift(${mode}, ${autoDisengage}, ${torque})...`);
    const result = (await this.#raw.setSmartShift(mode, autoDisengage, torque)) as SmartShiftState;
    log(`setSmartShift: ${result.mode}`);
    return result;
  }

  async getHostInfo(): Promise<HostInfo> {
    log("getHostInfo...");
    const info = (await this.#raw.getHostInfo()) as HostInfo;
    log(`getHostInfo: host ${info.currentHost + 1} of ${info.numHosts}`);
    return info;
  }

  async getFirmware(): Promise<Firmware[]> {
    log("getFirmware...");
    const fw = (await this.#raw.getFirmware()) as Firmware[];
    log(`getFirmware: ${fw.length} entities`);
    return fw;
  }

  async getButtons(): Promise<Control[]> {
    log("getButtons...");
    const btns = (await this.#raw.getButtons()) as Control[];
    log(`getButtons: ${btns.length} controls`);
    return btns;
  }

  async getHiResWheel(): Promise<{
    highResolution: boolean;
    inverted: boolean;
    diverted: boolean;
  }> {
    log("getHiResWheel...");
    return (await this.#raw.getHiResWheel()) as {
      highResolution: boolean;
      inverted: boolean;
      diverted: boolean;
    };
  }

  async setHiResWheel(
    highResolution: boolean,
    inverted: boolean,
  ): Promise<{ highResolution: boolean; inverted: boolean }> {
    log(`setHiResWheel(${String(highResolution)}, ${String(inverted)})...`);
    return (await this.#raw.setHiResWheel(highResolution, inverted)) as {
      highResolution: boolean;
      inverted: boolean;
    };
  }

  async getThumbwheel(): Promise<{ mode: string; inverted: boolean; diverted: boolean }> {
    log("getThumbwheel...");
    return (await this.#raw.getThumbwheel()) as {
      mode: string;
      inverted: boolean;
      diverted: boolean;
    };
  }

  async setThumbwheel(
    diverted: boolean,
    inverted: boolean,
  ): Promise<{ mode: string; inverted: boolean; diverted: boolean }> {
    log(`setThumbwheel(${String(diverted)}, ${String(inverted)})...`);
    return (await this.#raw.setThumbwheel(diverted, inverted)) as {
      mode: string;
      inverted: boolean;
      diverted: boolean;
    };
  }

  async getFriendlyName(): Promise<string> {
    log("getFriendlyName...");
    return this.#raw.getFriendlyName();
  }

  async getHostName(hostIndex: number): Promise<string> {
    return this.#raw.getHostName(hostIndex);
  }

  async setHostName(hostIndex: number, name: string): Promise<void> {
    log(`setHostName(${String(hostIndex)}, "${name}")...`);
    await this.#raw.setHostName(hostIndex, name);
  }

  async getHostOsVersion(
    hostIndex: number,
  ): Promise<{ osType: string; major: number; minor: number }> {
    return (await this.#raw.getHostOsVersion(hostIndex)) as {
      osType: string;
      major: number;
      minor: number;
    };
  }

  async exportConfig(): Promise<string> {
    log("exportConfig...");
    return this.#raw.exportConfig();
  }

  getSupportedSections(): unknown {
    return this.#raw.getSupportedSections();
  }

  async getButtonReporting(
    cid: number,
  ): Promise<{ cid: number; flags: number; diverted: boolean; remappedCid: number }> {
    return (await this.#raw.getButtonReporting(cid)) as {
      cid: number;
      flags: number;
      diverted: boolean;
      remappedCid: number;
    };
  }

  async setButtonReporting(
    cid: number,
    flags: number,
    remappedCid: number,
  ): Promise<{ cid: number; diverted: boolean; remappedCid: number }> {
    log(`setButtonReporting(${String(cid)}, ${String(flags)}, ${String(remappedCid)})...`);
    return (await this.#raw.setButtonReporting(cid, flags, remappedCid)) as {
      cid: number;
      diverted: boolean;
      remappedCid: number;
    };
  }

  async switchHost(hostIndex: number): Promise<void> {
    log(`switchHost(${String(hostIndex)})...`);
    await this.#raw.switchHost(hostIndex);
  }

  /** Register a callback for unsolicited HID++ notifications (diverted buttons, scroll, etc.) */
  onNotification(callback: (n: HidppNotification) => void): void {
    this.#raw.setNotificationCallback((obj: HidppNotification) => {
      log(
        `notification: feature=0x${obj.featureId.toString(16).padStart(4, "0")} fn=${String(obj.functionId)}`,
      );
      callback(obj);
    });
  }
}
