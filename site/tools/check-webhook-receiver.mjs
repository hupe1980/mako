import assert from "node:assert/strict";
import { readFile } from "node:fs/promises";
import test from "node:test";
import { Webhook } from "standardwebhooks";

test("the Express receiver accepts the mako sender's signed bytes and refuses a changed body", async t => {
  const guide = await readFile(new URL("../content/docs/architecture/erp-integration.md", import.meta.url), "utf8");
  const vector = JSON.parse(await readFile(new URL("../../crates/mako-service/tests/fixtures/webhook.json", import.meta.url), "utf8"));
  const example = guide.split("### TypeScript / Node.js (Express)")[1].split("```typescript\n")[1].split("```")[0];
  assert.match(example, /import \{ Webhook \} from "standardwebhooks"/);
  const setup = example.match(/const webhook = (new Webhook\(.*\));/)[1].replace("!)", ")");
  const verify = example.match(/event = (webhook\.verify\([\s\S]*?\}\));/)[1];
  const receive = new Function("Webhook", "process", "req", `const webhook = ${setup}; const id = req.get("webhook-id"); return ${verify};`);
  const process = { env: { MAKOD_ERP_WEBHOOK_SECRET: vector.credential } };
  const headers = {
    "webhook-id": vector.id,
    "webhook-timestamp": String(vector.timestamp),
    "webhook-signature": vector.signature,
  };
  t.mock.method(Date, "now", () => vector.timestamp * 1000);
  const request = { body: Buffer.from(vector.body), get: name => headers[name] };
  assert.deepEqual(receive(Webhook, process, request), JSON.parse(vector.body));
  request.body = Buffer.from(vector.body + " ");
  assert.throws(() => receive(Webhook, process, request));
});
