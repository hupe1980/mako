// A long shell command must scroll inside its code block at narrow viewport widths.
import assert from "node:assert/strict";
import { readFile } from "node:fs/promises";
import { chromium } from "playwright";

const output = new URL("../public/", import.meta.url);
const browser = await chromium.launch();
try {
  for (const file of ["index.html", "de/index.html"]) {
    const html = await readFile(new URL(file, output), "utf8");
    const page = await browser.newPage({ javaScriptEnabled: false });
    const css = await readFile(new URL("style.css", output));
    await page.route("**/*", async route => {
      const url = new URL(route.request().url());
      if (url.pathname.endsWith("/style.css")) {
        await route.fulfill({ contentType: "text/css", body: css });
      } else {
        await route.abort();
      }
    });
    for (const width of [320, 1280]) {
      await page.setViewportSize({ width, height: 860 });
      await page.setContent(html);
      const metrics = await page.evaluate(() => ({
        grid: getComputedStyle(document.querySelector(".why-grid")).display,
        pageWidth: document.documentElement.scrollWidth,
      }));
      assert.equal(metrics.grid, "grid", `${file} must load the published stylesheet`);
      assert.equal(metrics.pageWidth, width, `${file} overflows at ${width}px`);
    }
    await page.close();

    const trace = await browser.newPage({ reducedMotion: "reduce" });
    const scriptUrl = html.match(/src="([^"]*\/validator\/trace\.js[^"]*)"/)[1];
    const pageUrl = new URL(file, new URL("../", scriptUrl)).href;
    await trace.route("**/*", async route => {
      const url = new URL(route.request().url());
      if (url.href === pageUrl) return route.fulfill({ contentType: "text/html", body: html });
      const name = url.pathname.split("/").pop();
      const type = { "trace.js": "text/javascript", "module.js": "text/javascript", "mako.wasm": "application/wasm" }[name];
      if (!type || !url.pathname.includes("/validator/")) return route.abort();
      return route.fulfill({ contentType: type, body: await readFile(new URL("validator/" + name, output)) });
    });
    await trace.goto(pageUrl);
    const fixture = new URL("../../tools/mako-wasm/tests/fixtures/mixed-price-sheet.edi", import.meta.url);
    const mixed = await readFile(fixture, "utf8");
    const input = trace.locator(".trace-file input");
    const labels = await trace.locator("#trace-ui").evaluate(node => JSON.parse(node.textContent));
    await input.setInputFiles({ name: "mixed.edi", mimeType: "text/plain", buffer: Buffer.from(mixed) });
    await trace.getByText(labels.batch.replace("{n}", "2").replace("{ready}", "1"), { exact: true }).waitFor();
    const firstBlocked = mixed.replace("LIN+1++", "LIN+2++");
    await input.setInputFiles({ name: "blocked.edi", mimeType: "text/plain", buffer: Buffer.from(firstBlocked) });
    await trace.getByText(labels.blocked, { exact: true }).waitFor();
    assert.equal(await trace.locator('[data-stage="check"] .trace-ok').count(), 0);
    await trace.close();
  }
  console.log("Landing pages fit 320px and 1280px in English and German.");
} finally {
  await browser.close();
}
