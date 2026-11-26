// Exercise the published page with its real WASM. Only its static boot assets
// are served; each observed request after readiness fails the privacy check.
import assert from "node:assert/strict";
import { fileURLToPath } from "node:url";
import { readFile } from "node:fs/promises";
import { gzipSync, deflateRawSync } from "node:zlib";
import { chromium, firefox, webkit } from "playwright";
import { MAX } from "../static/validator/module.js";

const output = new URL("../public/", import.meta.url);
const assets = new Set(["validator/", "de/validator/", "img/mako-mark.svg", "style.css",
  "js/search.js", "js/zoom.js", "validator/validator.js", "validator/module.js", "validator/mako.wasm"]);
const types = { js: "text/javascript", css: "text/css", svg: "image/svg+xml", wasm: "application/wasm" };
const html = await readFile(new URL("validator/index.html", output), "utf8");
const site = new URL("../", html.match(/data-wasm="([^"]+)"/)[1]);
const marker = "<b>𝄞 Prüfstand</b>";

async function exercise(browser, lang, colorScheme) {
  const context = await browser.newContext({
    serviceWorkers: "block", colorScheme, viewport: { width: 320, height: 860 },
  });
  const errors = [];
  context.on("weberror", e => errors.push(e.error().message));
  const requests = [];
  let checking = false;
  context.on("request", req => { if (checking) requests.push(req.method() + " " + req.url()); });
  const unexpected = [];
  await context.route("**/*", async route => {
    const req = route.request();
    const url = new URL(req.url());
    const path = url.pathname.slice(site.pathname.length);
    if (checking || req.method() !== "GET" || url.origin !== site.origin ||
        !url.pathname.startsWith(site.pathname) || !assets.has(path) ||
        (url.search && !(path === "validator/validator.js" && /^\?h=[a-f0-9]+$/.test(url.search)))) {
      unexpected.push(url.pathname);
      return route.abort();
    }
    const doc = path.endsWith("/");
    await route.fulfill({
      path: fileURLToPath(new URL(path + (doc ? "index.html" : ""), output)),
      contentType: doc ? "text/html" : types[path.split(".").pop()],
    });
  });
  try {
    const page = await context.newPage();
    page.setDefaultTimeout(10000);
    const url = new URL(lang === "de" ? "de/validator/" : "validator/", site).href;
    async function open(fragment = "") {
      checking = false;
      // A new document must decode the fragment during initialisation.
      await page.goto("about:blank");
      await page.goto(url + fragment);
      await page.locator(".ps-chip-btn").first().waitFor();
      await page.waitForLoadState("networkidle");
      checking = true;
    }
    await open();
    const policy = await page.locator('meta[http-equiv="Content-Security-Policy"]').getAttribute("content");
    assert.match(policy, /(?:^|;)\s*connect-src 'self'\s*(?:;|$)/);
    const scripts = policy.match(/(?:^|;)\s*script-src ([^;]+)/)[1].trim().split(/\s+/);
    assert.ok(scripts.includes("'self'") && scripts.every(s => ["'self'", "'unsafe-inline'", "'wasm-unsafe-eval'"].includes(s)));
    const ui = await page.locator("#ps-ui").evaluate(n => JSON.parse(n.textContent));
    const waitStatus = expected => page.waitForFunction(
      value => document.querySelector("#ps-status").textContent === value, expected,
    );
    const editor = page.locator("#ps-text");
    const share = page.getByRole("button", { name: ui.share, exact: true });
    const dialog = page.getByRole("dialog", { name: ui.share_title });
    const chip = page.locator(".ps-chip-btn").first();
    await chip.focus();
    await page.keyboard.press("Enter");
    await share.click();
    assert.match(page.url(), /#beispiel=/);
    const sample = await editor.inputValue();
    const unknown = sample.replace(/(UTILMD:D:[^:]+:UN:)[^']+/, "$1UNKNOWN");
    assert.notEqual(unknown, sample);
    await editor.fill(unknown);
    await page.getByText(ui.available_formats.split("{formats}")[0], { exact: false }).waitFor();
    assert.match(await page.locator(".ps-finding").first().textContent(), /S2\.2/);
    const privateText = sample.replace("UNB+UNOC", "UNB+UNOY").replace("UNT+", "FTX+AAI+++" + marker + "'UNT+");
    assert.notEqual(privateText, sample);
    await editor.fill(privateText);
    await page.locator(".ps-raw").filter({ hasText: marker }).waitFor();
    assert.equal(await page.locator(".ps-raw b").count(), 0);
    assert.equal(await page.locator(".ps-raw").last().textContent(), sample.match(/UNT\+[^']+'/)[0]);
    assert.equal(await page.evaluate(() => document.documentElement.scrollWidth), 320, lang + " result overflows");
    assert.equal(page.url(), url);
    await share.focus();
    await page.keyboard.press("Enter");
    await dialog.waitFor();
    await page.keyboard.press("Escape");
    await dialog.waitFor({ state: "hidden" });
    assert.equal(page.url(), url);
    await share.click();
    await dialog.getByRole("button", { name: ui.share_confirm }).click();
    await page.waitForFunction(() => location.hash.startsWith("#nachricht="));
    const fragment = new URL(page.url()).hash;
    await editor.fill(privateText.replace(marker, marker + "2"));
    await page.locator(".ps-raw").filter({ hasText: marker + "2" }).waitFor();
    await share.click();
    await page.keyboard.press("Escape");
    await dialog.waitFor({ state: "hidden" });
    assert.equal(page.url(), url);
    await open(fragment);
    await waitStatus(ui.from_link);
    assert.equal(await editor.inputValue(), privateText);
    const file = page.locator("#ps-file");
    await file.setInputFiles({ name: "sample.gz", mimeType: "application/gzip", buffer: gzipSync(sample) });
    await page.waitForFunction(expected => document.querySelector("#ps-text").value === expected, sample);
    assert.equal(page.url(), url);
    await file.setInputFiles({ name: "large.gz", mimeType: "application/gzip", buffer: gzipSync(Buffer.alloc(MAX + 1, 32)) });
    await waitStatus(ui.too_big);
    assert.equal(await editor.inputValue(), sample);
    // A fragment exactly at the limit is accepted; the next byte is refused.
    for (const size of [MAX, MAX + 1]) {
      const data = deflateRawSync(Buffer.alloc(size, 32)).toString("base64url");
      await open("#nachricht=" + data);
      await waitStatus(size === MAX ? ui.from_link : ui.too_big);
      assert.equal((await editor.inputValue()).length, size === MAX ? MAX : 0);
    }
    assert.deepEqual(requests, []);
    assert.deepEqual(unexpected, []);
    assert.deepEqual(errors, []);
  } finally {
    await context.close();
  }
}

for (const engine of [chromium, firefox, webkit]) {
  const browser = await engine.launch();
  try {
    for (const [lang, scheme] of [["en", "light"], ["de", "dark"]]) await exercise(browser, lang, scheme);
    console.log(engine.name() + " passed validator input, keyboard, narrow layout, consent and network checks.");
  } finally {
    await browser.close();
  }
}
