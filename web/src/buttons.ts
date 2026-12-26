import type { Device } from "./device";
import { el } from "./dom";
import { logError } from "./log";

const BUTTON_NAMES: Record<number, string> = {
  50: "Left Click",
  51: "Right Click",
  80: "Left Click",
  81: "Right Click",
  82: "Middle Click",
  83: "Back",
  86: "Forward",
  195: "Gesture",
  196: "Mode Shift",
  215: "Thumbwheel Click",
  199: "Dictation",
  200: "Emoji",
  110: "Screen Capture",
};

export interface Button {
  cid: number;
  divertable: boolean;
}

function mapping(cid: number, state: { diverted: boolean; remappedCid: number }): string {
  if (state.diverted) return "divert";
  return String(state.remappedCid || cid);
}

function remapControl(
  device: Device,
  cid: number,
  targets: Button[],
): { select: HTMLSelectElement; load: () => Promise<void> } {
  const select = el("select", { class: "remap-select" });
  select.disabled = true;
  select.append(new Option("Loading…", ""));
  const name = BUTTON_NAMES[cid] ?? "Control " + String(cid);
  select.append(new Option(name + " (default)", String(cid)));
  for (const target of targets) {
    if (target.cid === cid) continue;
    const label = BUTTON_NAMES[target.cid] ?? "CID " + String(target.cid);
    select.append(new Option(label, String(target.cid)));
  }
  select.append(new Option("→ divert to software", "divert"));

  let current = "";
  function show(value: string): void {
    current = value;
    if (!Array.from(select.options).some((option) => option.value === current)) {
      select.append(new Option("CID " + current, current));
    }
    select.value = current;
  }

  async function load(): Promise<void> {
    try {
      const state = await device.getButtonReporting(cid);
      select.remove(0);
      show(mapping(cid, state));
      select.disabled = false;
    } catch (error) {
      select.replaceChildren(new Option("Unavailable", ""));
      logError(String(error));
    }
  }

  async function save(): Promise<void> {
    select.disabled = true;
    try {
      const divert = select.value === "divert";
      const result = await device.setButtonReporting(
        cid,
        divert ? 0x03 : 0x02,
        divert ? 0 : Number(select.value),
      );
      show(mapping(cid, result));
    } catch (error) {
      select.value = current;
      logError(String(error));
    } finally {
      select.disabled = false;
    }
  }
  select.addEventListener("change", () => {
    void save();
  });
  return { select, load };
}

export function buttonPanel(
  buttons: Button[],
  device: Device | null,
): { section: HTMLDivElement; load: () => Promise<void> } {
  const section = el("div", { class: "section" });
  section.append(el("div", { class: "section-label" }, "Buttons"));
  const targets = buttons.filter((button) => button.divertable);
  const loaders: (() => Promise<void>)[] = [];

  for (const { cid, divertable } of buttons) {
    const item = el(
      "div",
      { class: "button-item" },
      el(
        "span",
        { class: "cid", "data-cid": String(cid) },
        "0x" + cid.toString(16).padStart(4, "0"),
      ),
      el("span", { class: "name" }, BUTTON_NAMES[cid] ?? "Control " + String(cid)),
    );
    if (device && divertable) {
      const control = remapControl(device, cid, targets);
      item.append(control.select);
      loaders.push(control.load);
    }
    section.append(item);
  }

  async function load(): Promise<void> {
    for (const read of loaders) {
      if (!section.isConnected) return;
      await read();
    }
  }
  return { section, load };
}
