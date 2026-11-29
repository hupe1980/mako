// Load the validator on demand so both pages share the cached module.

import { MessageTooLarge, el, load, readFile } from "./module.js";

const root = document.querySelector(".trace");
if (root) start(root);

function start(root) {
  const UI = JSON.parse(document.getElementById("trace-ui").textContent);
  const LANG = root.dataset.lang === "de" ? "de-DE" : "en-GB";
  const status = root.querySelector(".trace-status");
  const open = root.querySelector(".trace-open");
  const stages = Object.fromEntries(
    [...root.querySelectorAll(".trace-stage")].map((s) => [s.dataset.stage, s]),
  );
  const fill = (s, vars) => s.replace(/\{(\w+)\}/g, (_, k) => vars[k] ?? "");
  const due = new Intl.DateTimeFormat(LANG, {
    timeZone: "Europe/Berlin", weekday: "short", day: "2-digit", month: "2-digit",
    hour: "2-digit", minute: "2-digit",
  });
  // A source cited at length („… — refines this into …") shows its citation.
  const cite = (q) => q.split(" — ")[0];
  const still = matchMedia("(prefers-reduced-motion: reduce)").matches;

  let call = null;
  let loading = null;
  const ready = () =>
    (loading ??= (status.textContent = UI.loading, load(root.dataset.wasm)).then((c) => {
      call = c;
      status.textContent = "";
      if (!c) throw new Error("WebAssembly");
      return c;
    }));

  let run = 0;
  async function trace(text, sample, mine) {
    try {
      await ready();
    } catch (err) {
      status.textContent = `${UI.failed} (${err.message})`;
      return;
    }
    if (mine !== run) return;
    const answer = call({ op: "check", text, empfangen: new Date().toISOString() });
    open.href = root.dataset.validator + (sample ? `#beispiel=${encodeURIComponent(sample)}` : "");
    for (const s of Object.values(stages)) {
      s.classList.remove("is-on", "is-bad");
      s.querySelector(".trace-live").replaceChildren();
    }
    const messages = answer.ok?.nachrichten;
    if (!messages?.length || messages[0].fehler) {
      status.textContent = UI.not_edifact;
      return;
    }
    status.textContent = messages.length > 1
      ? fill(UI.batch, { n: messages.length, ready: messages.filter(m => m.sendbar).length })
      : "";
    const m = messages[0];
    const lines = view(m);
    for (const [i, key] of ["in", "check", "route", "frist", "answer", "out"].entries()) {
      if (!still) await new Promise((r) => setTimeout(r, i === 0 ? 0 : 260));
      if (mine !== run) return; // a newer message took over
      const stage = stages[key];
      stage.querySelector(".trace-live").replaceChildren(...lines[key].filter(Boolean));
      stage.classList.add("is-on");
      if (key === "check" && !m.sendbar) stage.classList.add("is-bad");
    }
  }

  /** What each stage says about `m`: elements, every value as text. */
  function view(m) {
    const errors = m.befunde.filter((b) => b.schwere === "fehler").length;
    const a = m.antwort;
    const contrl = (m.fristen ?? []).find((f) => f.was === "CONTRL");
    return {
      in: [el("span", { class: "trace-mono" }, `${m.absender ?? "?"} → ${m.empfaenger ?? "?"}`), el("span", {}, `${m.typ ?? ""} ${m.formatversion ?? ""}`)],
      check: [
        el("span", {}, `AHB ${m.ahb ?? "?"} · ${fill(UI.segments, { n: m.segmente.length })}`),
        m.sendbar
          ? el("span", { class: "trace-ok" }, m.befunde.length ? fill(UI.findings, { n: m.befunde.length }) : `✓ ${UI.no_findings}`)
          : el("span", { class: "trace-err" }, errors ? fill(UI.errors, { n: errors }) : UI.blocked),
        m.befunde.length ? el("span", {}, m.befunde[0].text) : null,
      ],
      route: [
        el("span", {}, `PID ${m.pid ?? "—"}${m.anwendungsfall ? ` · ${m.anwendungsfall}` : ""}`),
        m.route
          ? el("span", { class: "trace-mono" }, `${m.route.crate} · ${m.route.workflow}`)
          : el("span", {}, UI.no_route),
      ],
      frist: a && a.faellig
        ? [
            el("strong", {}, fill(UI.answers_by, { who: a.durch, when: due.format(new Date(a.faellig)) })),
            a.entscheidungsbaum && el("span", {}, fill(UI.decided_by, { ebd: a.entscheidungsbaum })),
            el("span", { class: "trace-src" }, cite(a.quelle)),
          ]
        : contrl
          ? [el("strong", {}, fill(UI.contrl_by, { when: due.format(new Date(contrl.faellig)) })), el("span", { class: "trace-src" }, contrl.quelle)]
          : [],
      answer: [
        m.aperak && el("strong", {}, UI[`aperak_${m.aperak.art}`]),
        m.aperak && el("span", { class: "trace-src" }, m.aperak.quelle),
        a && el("span", {}, `${UI.then} ${a.pids[0]} / ${a.pids[1]}`),
      ],
      out: [],
    };
  }

  for (const chip of root.querySelectorAll("[data-sample]")) {
    chip.addEventListener("click", async () => {
      const mine = ++run;
      try {
        await ready();
      } catch (err) {
        status.textContent = `${UI.failed} (${err.message})`;
        return;
      }
      if (mine !== run) return;
      const s = call({ op: "sample", name: chip.dataset.sample });
      if (s.ok) trace(s.ok.text, chip.dataset.sample, mine);
    });
  }
  root.querySelector(".trace-file input").addEventListener("change", async (e) => {
    const file = e.target.files[0];
    e.target.value = "";
    if (!file) return;
    const mine = ++run;
    try {
      const text = await readFile(file);
      if (mine === run) trace(text, null, mine);
    } catch (err) {
      if (mine === run) status.textContent = err instanceof MessageTooLarge ? UI.too_big : UI.bad_file;
    }
  });
}
