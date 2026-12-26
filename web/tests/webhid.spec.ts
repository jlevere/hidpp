import { expect, test, type Page } from "@playwright/test";
import { createServer, type ViteDevServer } from "vite";

let server: ViteDevServer;
let url: string;

test.beforeAll(async () => {
  server = await createServer({ server: { host: "127.0.0.1", port: 0 } });
  await server.listen();
  url = server.resolvedUrls!.local[0]!;
});

test.afterAll(async () => {
  await server.close();
});

async function fakeDevice(page: Page, mode: "normal" | "silent" | "error" | "rejected") {
  await page.addInitScript((mode) => {
    const features = [0, 1, 5, 0x2201, 0x2111, 0x1814, 0x1815, 0x1b04];
    const name = new TextEncoder().encode('Test "Mouse"');
    const state = { listeners: 0, closes: 0, writes: [] as number[][], config: "" };
    class Mouse extends EventTarget {
      vendorId = 0x046d;
      productId = 0xb034;
      opened = false;
      async open() {
        this.opened = true;
      }
      async close() {
        this.opened = false;
        state.closes++;
      }
      override addEventListener(...args: Parameters<EventTarget["addEventListener"]>) {
        state.listeners++;
        super.addEventListener(...args);
      }
      override removeEventListener(...args: Parameters<EventTarget["removeEventListener"]>) {
        state.listeners--;
        super.removeEventListener(...args);
      }
      async sendReport(reportId: number, bytes: Uint8Array) {
        if (mode === "rejected") throw new Error("write refused");
        const [dev, index, op] = bytes;
        const fn = op! >> 4;
        const feature = features[bytes[3]!] ?? 0;
        const params = new Map([
          ["0:1", [4, 5, 0x5a]],
          ["0:0", [1]],
          ["1:0", [features.length - 1]],
          ["1:1", [feature >> 8, feature & 255]],
          ["2:0", [name.length]],
          ["2:1", [...name]],
          ["3:2", [0, 3, 32]],
          ["4:1", [2, 40, 15]],
          ["5:0", [1, 0]],
          ["6:3", []],
          ["7:0", [1]],
          ["7:1", [0, 83, 0, 83, 1]],
          ["7:2", [0, 83, 1, 0, 0]],
        ]).get(index + ":" + fn);
        if (!params) state.writes.push([...bytes]);
        const reply = new Uint8Array(19);
        reply.set([dev!, index!, op!, ...(params ?? [...bytes.slice(3)])]);
        if (mode === "error" || (index === 7 && fn === 3)) reply.set([dev!, 0xff, index!, op!, 8]);
        const data = new DataView(reply.buffer, 0, mode === "silent" ? 3 : 19);
        this.dispatchEvent(Object.assign(new Event("inputreport"), { reportId, data }));
      }
    }
    const mouse = new Mouse();
    Object.assign(window, { state });
    Object.defineProperty(navigator, "hid", { value: { requestDevice: async () => [mouse] } });
    Object.defineProperty(navigator, "clipboard", {
      value: {
        writeText: async (s: string) => {
          state.config = s;
        },
      },
    });
  }, mode);
  await page.goto(url);
  await page.getByRole("button", { name: "Connect" }).click();
}

test("connect reads only, export retains settings and back releases the device", async ({
  page,
}) => {
  await fakeDevice(page, "normal");
  await expect(page.locator(".dpi-value")).toHaveText("800");
  await page.getByRole("button", { name: "export config" }).click();
  await expect(page.getByText("copied")).toBeVisible();
  await page.getByRole("button", { name: "← back" }).click();
  await expect(page.getByRole("button", { name: "Connect" })).toBeEnabled();
  const state = await page.evaluate(() => Reflect.get(window, "state"));
  expect(state.writes).toEqual([]);
  expect(state.listeners).toBe(0);
  expect(state.closes).toBe(1);
  expect(state.config).toContain('pid = "B034"');
  expect(state.config).toContain('protocol = "4.5"');
  expect(state.config).toContain('mode = "ratchet"');
  expect(state.config).toContain("auto_disengage = 40");
  expect(state.config).toContain("torque = 15");
  await page.getByRole("button", { name: "Connect" }).click();
  await expect(page.locator(".dpi-value")).toHaveText("800");
  expect(await page.evaluate(() => Reflect.get(window, "state").listeners)).toBe(1);
});

for (const [mode, message] of [
  ["silent", "timed out"],
  ["error", "device busy"],
  ["rejected", "write refused"],
] as const) {
  test(mode + " discovery releases the device", async ({ page }) => {
    await fakeDevice(page, mode);
    await expect(page.locator(".status")).toContainText(message);
    await expect(page.getByRole("button", { name: "Connect" })).toBeEnabled();
    expect(await page.evaluate(() => Reflect.get(window, "state"))).toMatchObject({
      listeners: 0,
      closes: 1,
    });
  });
}

test("demo works without WebHID and disables device writes", async ({ page }) => {
  await page.addInitScript(() => {
    Reflect.deleteProperty(Navigator.prototype, "hid");
  });
  await page.goto(url + "?demo");
  await page.getByText("browse demo catalog", { exact: false }).click();
  await page
    .getByRole("button", { name: /MX Master 3S/ })
    .first()
    .click();
  await expect(page.locator(".demo-tag")).toBeVisible();
  await expect(page.locator('input[type="number"]')).toBeDisabled();
});

test("a rejected remap restores the device's last confirmed setting", async ({ page }) => {
  await fakeDevice(page, "normal");
  const select = page.locator(".remap-select");
  await expect(select).toHaveValue("divert");
  await select.selectOption("83");
  await expect(select).toBeEnabled();
  await expect(select).toHaveValue("divert");
  const writes = await page.evaluate(() => Reflect.get(window, "state").writes);
  expect(writes).toHaveLength(1);
  expect(writes[0].slice(3, 8)).toEqual([0, 83, 2, 0, 83]);
});
