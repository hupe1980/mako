+++
title = "Smart-meter price cap — what may an iMSys cost?"
description = "What an intelligentes Messsystem may cost you per year under § 30 MsbG, from your consumption, PV, wallbox or § 14a device, and what the Netzbetreiber pays."
template = "validator-tool.html"
path = "rechner/smart-meter"

[extra]
tool = "pog"
family = "rechner"

[extra.ui]
privacy = "Runs in your browser · nothing leaves this tab"
no_js = "This tool runs in your browser, so it needs JavaScript."
no_wasm = "This browser cannot run WebAssembly, which this tool needs."
loading = "Loading …"
load_failed = "The tool did not load"
no_match = "Nothing matches."
title = "What may your smart meter cost?"
lede = "§ 30 MsbG caps what the Messstellenbetreiber may charge for an **intelligentes Messsystem** — split between you and your Netzbetreiber. Enter what you know."
verbrauch_label = "Consumption (kWh a year)"
leistung_label = "PV or plant (kW)"
sect14a_label = "Heat pump or wallbox under § 14a EnWG"
optional_label = "At my own request (optional installation)"
you_pay = "You pay at most {eur} a year"
angemessen = "No fixed cap: § 30 Abs. 1 Nr. 1 allows an „angemessenes“ charge"
before = "Before 2025 the § 30 schedule does not apply"
nb_pays = "Your Netzbetreiber pays up to {eur} on top."
steuer = "A Steuereinrichtung adds at most {eur} a year."
below_pflicht = "At ≤ 6 000 kWh, ≤ 2 kW (until 31 December 2026: ≤ 7 kW) and no § 14a device there is no duty to install (§ 29 Abs. 1 MsbG) — this is the cap if you ask for one (§ 30 Abs. 3)."
optional_note = "Optional installation at your own request (§ 30 Abs. 3 MsbG)."
source = "§ 30 MsbG, figures from 1 January 2025."

[extra.ui.bands]
Bis10000 = "§ 30 Abs. 1 Nr. 5 — over 6 000 up to 10 000 kWh."
Bis20000 = "§ 30 Abs. 1 Nr. 4 — over 10 000 up to 20 000 kWh, over 2 up to 15 kW (until 31 December 2026: over 7 kW), or a § 14a device."
Bis50000 = "§ 30 Abs. 1 Nr. 3 — over 20 000 up to 50 000 kWh, or over 15 up to 25 kW."
Bis100000 = "§ 30 Abs. 1 Nr. 2 — over 50 000 up to 100 000 kWh, or over 25 up to 100 kW."
Ueber100000 = "§ 30 Abs. 1 Nr. 1 — over 100 000 kWh or over 100 kW."
+++
