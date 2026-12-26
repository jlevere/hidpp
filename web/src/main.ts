import { buttonPanel, type Button } from "./buttons";
import { connect, ensureInit, isSupported, type Device } from "./device";
import { el } from "./dom";
import { log, logError } from "./log";
import type { Firmware } from "./types";
import { WasmDevice } from "hidpp-web";

log("HID++ Configurator starting...");
const app = document.getElementById("app") as HTMLDivElement;

const HOTSPOTS = [
  { cid: 82, name: "Middle Click", x: 71, y: 15 },
  { cid: 196, name: "Mode Shift", x: 81, y: 34 },
  { cid: 86, name: "Forward", x: 35, y: 43 },
  { cid: 0, name: "Thumbwheel", x: 55, y: 51.5 },
  { cid: 195, name: "Gesture", x: 8, y: 58 },
  { cid: 83, name: "Back", x: 45, y: 60 },
] as const;

const DPI_PRESETS = [400, 800, 1200, 1600, 2400, 3200] as const;

// ── Connect screen ──

function showConnect(): void {
  const root = el("div", { class: "connect" });
  root.append(el("h1", {}, "HID++"), el("p", {}, "Configure Logitech devices from your browser."));

  if (!isSupported()) {
    root.append(
      el("p", { style: "color: var(--error)" }, "WebHID not available. Use Chrome or Edge."),
    );
  } else {
    const status = el("div", { class: "status" });
    const btn = el("button", { class: "primary" }, "Connect");
    btn.addEventListener("click", () => {
      btn.setAttribute("disabled", "");
      status.textContent = "connecting...";
      void (async (): Promise<void> => {
        try {
          const device = await connect();
          if (!root.isConnected) {
            await device.close();
            return;
          }
          showDevice(device);
        } catch (e) {
          status.textContent = String(e);
          btn.removeAttribute("disabled");
        }
      })();
    });

    root.append(btn, status);
  }

  // Demo catalog is a useful "see what's supported before installing"
  // affordance but distracts from the primary Connect path on the
  // landing. Reach it by appending ?demo to the URL.
  if (new URLSearchParams(window.location.search).has("demo")) {
    const browse = el("button", { class: "browse" }, "browse demo catalog →");
    browse.addEventListener("click", () => {
      void showDemoPicker();
    });
    root.append(browse);
  }

  app.replaceChildren(root);
}

// ── Demo picker ──

async function showDemoPicker(): Promise<void> {
  await ensureInit();
  const json = WasmDevice.getDeviceCatalog();
  const catalog = (JSON.parse(json) as { devices: Record<string, unknown>[] }).devices;

  const root = el("div", { class: "demo-picker" });
  root.append(el("h2", {}, "Browse devices"));

  const groups = new Map<string, Record<string, unknown>[]>();
  const order = ["MOUSE", "KEYBOARD", "TRACKBALL", "PRESENTER", "TOUCHPAD", "DIAL"];
  const labels: Record<string, string> = {
    MOUSE: "mice",
    KEYBOARD: "keyboards",
    TRACKBALL: "trackballs",
    PRESENTER: "presenters",
    TOUCHPAD: "touchpads",
    DIAL: "dials",
  };

  for (const dev of catalog) {
    const t = dev.type as string;
    if (
      ["RECEIVER", "VIRTUAL_DEVICE", "CAMERA", "ILLUMINATION_LIGHT", "CONTEXTUAL_KEYS"].includes(t)
    )
      continue;
    const arr = groups.get(t) ?? [];
    arr.push(dev);
    groups.set(t, arr);
  }

  for (const type of order) {
    const devs = groups.get(type);
    if (devs === undefined || devs.length === 0) continue;
    root.append(el("div", { class: "demo-group-label" }, labels[type] ?? type));
    const grid = el("div", { class: "demo-grid" });
    for (const dev of devs) {
      const btn = el("button", {}, dev.displayName as string);
      btn.addEventListener("click", () => {
        showDemoDevice(dev);
      });
      grid.append(btn);
    }
    root.append(grid);
  }

  const back = el("button", { class: "browse", style: "margin-top: 2rem" }, "← back");
  back.addEventListener("click", () => {
    showConnect();
  });
  root.append(back);

  app.replaceChildren(root);
}

// ── Demo device view ──

function showDemoDevice(profile: Record<string, unknown>): void {
  const name = profile.displayName as string;
  const caps = profile.capabilities as Record<string, unknown> | undefined;
  const dpiInfo = caps?.highResolutionSensorInfo as Record<string, number> | undefined;
  const defaultDpi = dpiInfo?.defaultDpiValueSensorOff ?? 1000;

  // Extract thumbnail filename from pipeline:// URI.
  const thumbUri = (profile.thumbnail as string | undefined) ?? "";
  const thumbFile = thumbUri.includes("/") ? (thumbUri.split("/").pop() ?? "") : "";

  renderDevicePage({
    name,
    thumbnail: thumbFile,
    demo: true,
    battery: null,
    dpi: dpiInfo ? defaultDpi : null,
    dpiRange: dpiInfo
      ? {
          min: dpiInfo.minDpiValueSensorOff ?? 200,
          max: dpiInfo.maxDpiValueSensorOff ?? 4000,
          step: dpiInfo.stepsSensorOff ?? 50,
        }
      : null,
    smartShift:
      (caps?.scroll_wheel_capabilities as Record<string, boolean> | undefined)?.smartshift === true
        ? "Ratchet"
        : null,
    smartShiftAutoDisengage: 10,
    torque: 0,
    hiresWheel: null,
    thumbwheel: null,
    buttons: (
      (caps?.specialKeys as { programmable?: number[] } | undefined)?.programmable ?? []
    ).map((cid) => ({ cid, divertable: true })),
    hosts: (caps?.flow as { hostCount?: number } | undefined)?.hostCount ?? 0,
    hostCurrent: 0,
    hostSlots: [],
    firmware: [],
    features: [],
    friendlyName: null,
    device: null,
  });
}

// ── Live device view ──

function showDevice(device: Device): void {
  // Show loading state briefly, then load ALL data before rendering.
  app.replaceChildren(el("div", { class: "connect" }, el("p", {}, "Loading...")));

  void (async (): Promise<void> => {
    const data: PageData = {
      name: device.name,
      thumbnail: "",
      demo: false,
      battery: null,
      dpi: null,
      dpiRange: null,
      smartShift: null,
      smartShiftAutoDisengage: 0,
      torque: 0,
      hiresWheel: null,
      thumbwheel: null,
      buttons: [],
      hosts: 0,
      hostCurrent: 0,
      hostSlots: [],
      firmware: [],
      features: device.getFeatures(),
      friendlyName: null,
      device,
    };

    // Load all data in parallel.
    const results = await Promise.allSettled([
      device.getBattery().then((b) => {
        data.battery = b;
      }),
      device.getDpi().then((d) => {
        data.dpi = d;
      }),
      device.getSmartShift().then((s) => {
        data.smartShift = s.mode;
        data.smartShiftAutoDisengage = s.autoDisengage;
        data.torque = s.torque;
      }),
      device
        .getHiResWheel()
        .then((hw) => {
          data.hiresWheel = hw;
        })
        .catch(() => {
          /* optional */
        }),
      device
        .getThumbwheel()
        .then((tw) => {
          data.thumbwheel = tw;
        })
        .catch(() => {
          /* optional */
        }),
      device.getButtons().then((btns) => {
        data.buttons = btns;
      }),
      device.getHostInfo().then(async (h) => {
        data.hosts = h.numHosts;
        data.hostCurrent = h.currentHost;
        // Load per-slot OS info.
        for (let i = 0; i < h.numHosts; i++) {
          let osType = "Unknown";
          let major = 0;
          let minor = 0;
          let name = "";
          try {
            const os = await device.getHostOsVersion(i);
            osType = os.osType;
            major = os.major;
            minor = os.minor;
          } catch {
            /* */
          }
          try {
            name = await device.getHostName(i);
          } catch {
            /* */
          }
          data.hostSlots.push({ osType, major, minor, name });
        }
      }),
      device.getFirmware().then((fw) => {
        data.firmware = fw;
      }),
      device
        .getFriendlyName()
        .then((n) => {
          data.friendlyName = n;
        })
        .catch(() => {
          /* optional */
        }),
    ]);

    for (const r of results) {
      if (r.status === "rejected") {
        log(`Load warning: ${String(r.reason)}`);
      }
    }

    renderDevicePage(data);
  })();
}

interface PageData {
  name: string;
  thumbnail: string;
  demo: boolean;
  battery: { percentage: number; level: string; charging: string } | null;
  dpi: number | null;
  dpiRange: { min: number; max: number; step: number } | null;
  smartShift: string | null;
  smartShiftAutoDisengage: number;
  torque: number;
  hiresWheel: { highResolution: boolean; inverted: boolean } | null;
  thumbwheel: { mode: string; inverted: boolean } | null;
  buttons: Button[];
  hosts: number;
  hostCurrent: number;
  hostSlots: { osType: string; major: number; minor: number; name: string }[];
  firmware: Firmware[];
  features: { id: string; name: string }[];
  friendlyName: string | null;
  device: Device | null;
}

function renderDevicePage(data: PageData): void {
  const root = el("div", {});

  // Header.
  const metaParts: string[] = [];
  if (data.battery) metaParts.push(`${String(data.battery.percentage)}%`);
  if (data.friendlyName !== null && data.friendlyName !== "") metaParts.push(data.friendlyName);
  const meta = el("span", { class: "meta" }, metaParts.join(" · "));
  if (data.demo) {
    meta.textContent = "";
    meta.append(
      el(
        "span",
        {
          class: "demo-tag",
          title:
            "Read-only preview from the device catalog — connect a real device to change settings.",
        },
        "DEMO",
      ),
    );
  }
  const backBtn = el("button", { class: "btn-sm" }, "← back");
  backBtn.addEventListener("click", () => {
    if (!data.device) {
      showConnect();
      return;
    }
    backBtn.disabled = true;
    void data.device
      .close()
      .catch((e: unknown) => {
        logError(String(e));
      })
      .finally(showConnect);
  });
  const header = el("div", { class: "header" }, backBtn, el("h1", {}, data.name), meta);
  root.append(header);

  // Device image.
  // Use side.png from device assets if available, otherwise thumbnail, otherwise skip.
  const isMxMaster3s = data.name.includes("MX Master 3S");
  const imgSrc = isMxMaster3s
    ? new URL("../devices/assets/mx-master-3s/side.png", import.meta.url).href
    : data.thumbnail !== ""
      ? new URL(`../devices/thumbnails/${data.thumbnail}`, import.meta.url).href
      : "";

  if (imgSrc !== "") {
    const imgSection = el("div", { class: "device-image" });
    const imgInner = el("div", { class: "device-image-inner" });
    const img = el("img", { src: imgSrc, alt: data.name, draggable: "false" });
    img.addEventListener("error", () => {
      // Image not found — hide the section.
      imgSection.style.display = "none";
    });
    imgInner.append(img);

    // Only show hotspots for MX Master 3S (we have metadata for it).
    if (isMxMaster3s) {
      for (const h of HOTSPOTS) {
        const dot = el("button", {
          class: "hotspot",
          title: h.name,
          style: `left:${String(h.x)}%;top:${String(h.y)}%`,
        });
        dot.addEventListener("click", () => {
          const row = document.querySelector(
            `.button-item .cid[data-cid="${String(h.cid)}"]`,
          )?.parentElement;
          if (row) {
            row.scrollIntoView({ behavior: "smooth", block: "center" });
            row.style.background = "var(--dim)";
            setTimeout(() => {
              row.style.background = "";
            }, 1500);
          }
        });
        imgInner.append(dot);
      }
    }

    imgSection.append(imgInner);
    if (isMxMaster3s) {
      imgSection.append(
        el(
          "p",
          {
            style:
              "color: var(--muted); font-size: 0.7rem; text-align: center; margin-top: 0.5rem;",
          },
          "Click a highlighted button to jump to its settings.",
        ),
      );
    }
    root.append(imgSection);
  }

  if (data.dpi !== null || data.dpiRange !== null) root.append(dpiControls(data));

  // Scroll section.
  if (data.smartShift !== null || data.hiresWheel || data.thumbwheel) {
    const section = el("div", { class: "section" });
    section.append(el("div", { class: "section-label" }, "Scroll"));

    if (data.smartShift !== null) {
      const ratchet = el("button", {}, "ratchet");
      const free = el("button", {}, "free");
      const device = data.device;
      function display(mode: string): void {
        ratchet.classList.toggle("active", mode === "Ratchet");
        free.classList.toggle("active", mode === "FreeScroll");
      }
      display(data.smartShift);
      async function setMode(mode: string): Promise<void> {
        if (!device) return;
        ratchet.disabled = free.disabled = true;
        try {
          const state = await device.setSmartShift(mode, data.smartShiftAutoDisengage, data.torque);
          display(state.mode);
        } catch (e) {
          logError(String(e));
        } finally {
          ratchet.disabled = free.disabled = false;
        }
      }
      ratchet.disabled = free.disabled = !device;
      ratchet.addEventListener("click", () => {
        void setMode("ratchet");
      });
      free.addEventListener("click", () => {
        void setMode("freespin");
      });
      section.append(
        el(
          "div",
          { class: "row" },
          el("span", { class: "row-label" }, "Mode"),
          el("div", { class: "toggle" }, ratchet, free),
        ),
      );
    }

    // HiResWheel.
    if (data.hiresWheel) {
      const hw = data.hiresWheel;
      const hiresBtn = el("button", { class: "btn-sm" }, hw.highResolution ? "on" : "off");
      hiresBtn.classList.toggle("active", hw.highResolution);
      if (!data.demo) {
        hiresBtn.addEventListener("click", () => {
          void (async (): Promise<void> => {
            if (!data.device) return;
            try {
              const result = await data.device.setHiResWheel(!hw.highResolution, hw.inverted);
              hiresBtn.textContent = result.highResolution ? "on" : "off";
              hiresBtn.classList.toggle("active", result.highResolution);
              hw.highResolution = result.highResolution;
            } catch (e) {
              logError(`HiRes: ${String(e)}`);
            }
          })();
        });
      } else {
        hiresBtn.setAttribute("disabled", "");
      }
      section.append(
        el(
          "div",
          { class: "row" },
          el("span", { class: "row-label" }, "High resolution"),
          hiresBtn,
        ),
      );
    }

    // Thumbwheel.
    if (data.thumbwheel) {
      const tw = data.thumbwheel;
      const twNativeBtn = el("button", {}, "native");
      const twDivertBtn = el("button", {}, "diverted");
      if (tw.mode === "Native") twNativeBtn.classList.add("active");
      else twDivertBtn.classList.add("active");

      if (data.demo || !data.device) {
        twNativeBtn.setAttribute("disabled", "");
        twDivertBtn.setAttribute("disabled", "");
      } else {
        const device = data.device;
        async function setThumbwheel(divert: boolean): Promise<void> {
          twNativeBtn.disabled = twDivertBtn.disabled = true;
          try {
            const result = await device.setThumbwheel(divert, tw.inverted);
            twNativeBtn.classList.toggle("active", result.mode === "Native");
            twDivertBtn.classList.toggle("active", result.mode !== "Native");
          } catch (e) {
            logError(String(e));
          } finally {
            twNativeBtn.disabled = twDivertBtn.disabled = false;
          }
        }
        twNativeBtn.addEventListener("click", () => {
          void setThumbwheel(false);
        });
        twDivertBtn.addEventListener("click", () => {
          void setThumbwheel(true);
        });
      }

      section.append(
        el(
          "div",
          { class: "row" },
          el("span", { class: "row-label" }, "Thumbwheel"),
          el("div", { class: "toggle" }, twNativeBtn, twDivertBtn),
        ),
      );
    }

    root.append(section);
  }

  const buttons = buttonPanel(data.buttons, data.device);
  if (data.buttons.length > 0) root.append(buttons.section);

  // Host section.
  if (data.hosts > 0) {
    const section = el("div", { class: "section", id: "host-section" });
    section.append(el("div", { class: "section-label" }, "Easy-Switch"));
    for (let i = 0; i < data.hosts; i++) {
      const active = i === data.hostCurrent;
      const slot = data.hostSlots[i];
      const parts: string[] = [];
      if (slot !== undefined && slot.name !== "") parts.push(slot.name);
      else if (slot !== undefined && slot.osType !== "Unknown") parts.push(slot.osType);
      const slotDetail = parts.length > 0 ? ` · ${parts.join(" ")}` : "";
      const right = el("span", { class: "row-value" });
      if (active) {
        right.append(
          el(
            "span",
            { class: "btn-sm active", style: "color: var(--success); cursor: default" },
            "active",
          ),
        );
      } else if (!data.demo && data.device) {
        const switchBtn = el("button", { class: "btn-sm" }, "switch");
        const hostIdx = i;
        switchBtn.addEventListener("click", () => {
          if (confirm(`Switch to Slot ${String(hostIdx + 1)}? This will disconnect the mouse.`)) {
            void (async (): Promise<void> => {
              try {
                await data.device!.switchHost(hostIdx);
              } catch (e) {
                logError(`Switch host: ${String(e)}`);
              }
            })();
          }
        });
        right.append(switchBtn);
      }
      section.append(
        el(
          "div",
          { class: "row" },
          el(
            "span",
            { class: "row-label" },
            `${active ? "●" : "○"} Slot ${String(i + 1)}${slotDetail}`,
          ),
          right,
        ),
      );
    }
    root.append(section);
  }

  // Firmware.
  if (data.firmware.length > 0) {
    const section = el("div", { class: "section" });
    section.append(el("div", { class: "section-label" }, "Firmware"));
    for (const fw of data.firmware) {
      section.append(
        el(
          "div",
          { class: "fw-item" },
          el("span", { class: "fw-name" }, fw.name),
          el("span", { class: "fw-type" }, fw.type),
          el(
            "span",
            {},
            `v${fw.versionMajor.toString(16)}.${fw.versionMinor.toString(16).padStart(2, "0")}`,
          ),
        ),
      );
    }
    root.append(section);
  }

  // Features.
  if (data.features.length > 0) {
    const known = data.features.filter(
      (f) => f.name !== "Unknown" && !f.name.startsWith("Unknown"),
    );
    const unknown = data.features.filter(
      (f) => f.name === "Unknown" || f.name.startsWith("Unknown"),
    );

    const section = el("div", { class: "section" });
    section.append(
      el("div", { class: "section-label" }, `Features · ${String(data.features.length)}`),
    );
    const wrap = el("div", {});
    for (const f of known) {
      wrap.append(
        el(
          "span",
          { class: "feature-item" },
          el("span", { class: "fid" }, f.id),
          document.createTextNode(` ${f.name}`),
        ),
      );
    }

    if (unknown.length > 0) {
      const moreBtn = el("button", { class: "more-toggle" }, `+${String(unknown.length)} unknown`);
      let expanded = false;
      moreBtn.addEventListener("click", () => {
        expanded = !expanded;
        if (expanded) {
          // Add unknown features inline after the button.
          for (const f of unknown) {
            const item = el(
              "span",
              { class: "feature-item", "data-unknown": "true" },
              el("span", { class: "fid" }, f.id),
              document.createTextNode(` ${f.name}`),
            );
            wrap.append(item);
          }
          moreBtn.textContent = "collapse";
        } else {
          // Remove unknown features.
          wrap.querySelectorAll("[data-unknown]").forEach((el) => {
            el.remove();
          });
          moreBtn.textContent = `+${String(unknown.length)} unknown`;
        }
      });
      wrap.append(moreBtn);
    }

    section.append(wrap);
    root.append(section);
  }

  // Actions.
  if (data.device) {
    const section = el("div", { class: "section" });
    const exportBtn = el("button", { class: "btn-sm" }, "export config");
    exportBtn.addEventListener("click", () => {
      void (async (): Promise<void> => {
        if (!data.device) return;
        exportBtn.disabled = true;
        try {
          const toml = await data.device.exportConfig();
          await navigator.clipboard.writeText(toml);
          exportBtn.textContent = "copied";
        } catch (e) {
          logError(String(e));
          exportBtn.textContent = "export failed";
        } finally {
          exportBtn.disabled = false;
        }
        setTimeout(() => {
          exportBtn.textContent = "export config";
        }, 2000);
      })();
    });
    section.append(el("div", { class: "actions" }, exportBtn));
    root.append(section);
  }

  app.replaceChildren(root);
  void buttons.load();
}

function dpiControls(data: PageData): HTMLElement {
  const section = el("div", { class: "section" });
  const display = el("div", { class: "dpi-value" });
  const range = data.dpiRange ?? { min: 200, max: 8000, step: 50 };
  const attrs = { min: String(range.min), max: String(range.max), step: String(range.step) };
  const slider = el("input", { ...attrs, type: "range" });
  const input = el("input", { ...attrs, type: "number" });
  const presets = DPI_PRESETS.filter((dpi) => dpi >= range.min && dpi <= range.max).map((dpi) => {
    const button = el("button", {}, String(dpi));
    button.addEventListener("click", () => {
      void apply(dpi);
    });
    return button;
  });
  const controls = [slider, input, ...presets];
  function show(dpi: number): void {
    display.textContent = slider.value = input.value = String(dpi);
    for (const button of presets)
      button.classList.toggle("active", button.textContent === String(dpi));
  }
  let applied = data.dpi ?? range.min;
  async function apply(dpi: number): Promise<void> {
    if (!data.device || !Number.isInteger(dpi) || dpi < range.min || dpi > range.max) {
      show(applied);
      return;
    }
    for (const control of controls) control.disabled = true;
    try {
      applied = await data.device.setDpi(dpi);
    } catch (e) {
      logError(String(e));
    } finally {
      for (const control of controls) control.disabled = false;
      show(applied);
    }
  }
  slider.addEventListener("input", () => {
    input.value = slider.value;
  });
  input.addEventListener("input", () => {
    slider.value = input.value;
  });
  for (const field of [slider, input])
    field.addEventListener("change", () => {
      void apply(field.valueAsNumber);
    });
  if (!data.device) for (const control of controls) control.disabled = true;
  show(applied);
  section.append(
    el("div", { class: "section-label" }, "DPI"),
    display,
    el("div", { class: "dpi-controls" }, slider, input),
    el("div", { class: "dpi-presets" }, ...presets),
  );
  return section;
}

// Start.
showConnect();
log("Ready.");
