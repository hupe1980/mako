+++
title = "mako"
description = "Open-Source-Software für die Marktkommunikation (MaKo) für Strom und Gas. Prüfe BDEW-EDIFACT, automatisiere Lieferantenwechsel und rechne Ausfallarbeit ab."
template = "home.html"

[extra]
faq_title = "Häufige Fragen"
translated_from = "templates/index.html"
source_sha256 = "5ee6befb335038527263cd11b8f4a4faf525e4deb7f051c6c85d3edc150335c3"

eyebrow = "Rust · MIT oder Apache-2.0 · BDEW EDI@Energy"
hero_title = "Marktkommunikation und Abrechnung<br>für Strom und Gas."
hero_sub = "mako ist Open-Source-Software für die deutsche Marktkommunikation (MaKo). Prüfe EDIFACT gegen BDEW-Profile, automatisiere Lieferantenwechsel und rechne Ausfallarbeit im Redispatch 2.0 ab. Im mako Desk siehst du, wer bis wann antworten muss."

scope_label = "Umfang"
scope_note = """Welche Prüfidentifikatoren ein Workflow verarbeitet, zeigt dir die [PID-Referenz](@/docs/regulatory/pid-reference.md). Die aktuellen Zahlen findest du auf der [englischen Startseite](@/_index.md)."""

roles_title = "Wer nutzt mako?"
roles_lead = "Du wählst die Marktrollen für deine Installation. mako registriert deren Prozesse. Cedar-Regeln legen fest, wer die Prozesse einer Rolle lesen darf."

cards_title = "Was macht mako?"
why_title = "So läuft ein Formatwechsel ab"
why_lead = "In jedem datierten Profil findest du die Dateinamen und SHA-256-Prüfsummen der BDEW-Quelldokumente. Laufende Prozesse behalten beim Formatwechsel ihre ursprüngliche Formatversion."

[extra.pill]
name = "Werkzeuge"
text = "EDIFACT-Validator und vier Rechner für den Energiemarkt, im Browser"
path = "@/tools.md"

[[extra.cta]]
label = "Loslegen"
path = "@/docs/guide/getting-started.md"
lang = "de"

[[extra.cta]]
label = "Für Stadtwerke"
path = "@/docs/guide/for-utilities.md"
lang = "de"

[[extra.cta]]
label = "Nachricht prüfen"
path = "@/validator.md"
lang = "de"

[[extra.cta]]
label = "Zur Doku"
path = "@/docs/_index.md"
lang = "de"

[[extra.roles]]
abbr = "NB"
name = "Netzbetreiber"
text = """Beantwortet An- und Abmeldungen von Lieferanten nach den veröffentlichten \
Entscheidungsbäumen, rechnet die Netznutzung (NNE) ab, rechnet Mehr-/Mindermengen ab, \
meldet MaBiS-Summenzeitreihen und erfasst, ob der Außendienst einen Sperrauftrag ausgeführt hat."""
path = "@/docs/services/processd.md"
lang = "en"
link = "processd · netzbilanzd →"

[[extra.roles]]
abbr = "LF"
name = "Lieferant"
text = """Gewinnt und wechselt Kunden, bepreist Verträge gegen den Tarifkatalog, rechnet den \
Verbrauch ab, stellt E-Rechnungen nach EN 16931 aus (XRechnung, ZUGFeRD) und zieht per SEPA \
ein."""
path = "@/docs/services/billingd.md"
lang = "en"
link = "billingd · vertragd · invoicd →"

[[extra.roles]]
abbr = "MSB"
name = "Messstellenbetreiber"
text = """Führt die WiM-Geräteprozesse — Einbau, Wechsel des Messstellenbetreibers, \
Störungen —, verwaltet den Lebenszyklus des Smart-Meter-Gateways und liefert Messwerte an \
alle, die sie bekommen dürfen."""
path = "@/docs/services/edmd.md"
lang = "en"
link = "edmd · makod →"

[[extra.roles]]
abbr = "ESA"
name = "Energieserviceanbieter"
text = """Fragt beim Messstellenbetreiber ein Angebot an, bestellt die Messwerte und prüft die Rechnung anhand des angenommenen Angebots."""
path = "@/docs/services/makod.md"
lang = "en"
link = "makod — ESA-Nachrichten →"

[[extra.roles]]
abbr = "BKV"
name = "Bilanzkreisverantwortlicher"
text = """Empfängt seine Bilanzkreissummenzeitreihen vom BIKO, beantwortet sie mit einer \
Prüfmitteilung, nimmt den Datenstatus entgegen und fordert unter MaBiS seine \
Bilanzkreiszuordnungsliste und die Clearingliste BAS an."""
path = "@/docs/services/makod.md"
lang = "en"
link = "makod — MaBiS-Nachrichten →"

[[extra.roles]]
abbr = "TK"
name = "Transportkunde"
text = "Sendet Gasnominierungen und ordnet jede NOMRES-Bestätigung der ursprünglichen NOMINT zu."
path = "@/docs/reference/dvgw.md"
lang = "en"
link = "makod — Gasnominierungen →"

[[extra.roles]]
abbr = "EIV"
name = "Einsatzverantwortlicher"
text = """Erfasst Planungsdaten, Nichtbeanspruchbarkeiten, Stammdaten und Kostenblätter, die über den Kanal des Betreibers versendet werden. Verfolgt die Quittung des Data Providers. Bei einem Abruf gibt eine Person die Rückmeldung frei."""
path = "@/docs/reference/redispatch.md"
lang = "en"
link = "makod — Redispatch-Nachrichten →"

[[extra.cards]]
title = "EDIFACT und AS4"
text = "Prüfe EDI@Energy-Nachrichten und DVGW-Gasformate. Versende signierte und verschlüsselte Nachrichten über AS4 und prüfe die signierten Quittungen. Ordne jede Antwort der richtigen Anfrage zu, auch bei mehreren Vorgängen an einer Messlokation."
path = "@/docs/services/makod.md#answer-an-ims-vorabinformation"
lang = "en"
link = "WiM-Vorabinformation beantworten →"

[[extra.cards]]
title = "Marktdaten"
text = """Ein typisierter BO4E-Marktdaten-Hub — MaLo/MeLo, Verträge, Versorgungsstatus, \
Gerätekonfiguration, Netzbetreiberverzeichnis — mit dauerhafter Verteilung per CloudEvents \
und OIDC/JWT auf jeder Route."""
path = "@/docs/services/marktd.md"
lang = "en"
link = "marktd · vertragd · productd →"

[[extra.cards]]
title = "Messwesen und Abrechnung"
text = """Du rechnest EEG- und KWKG-Einspeisung, Netzentgelte und Bilanzierungsmengen ab. Bei Biogasanlagen mit Zuschlag weist der Beleg die Einspeisung bei Spotmarktpreisen bis einschließlich 2 ct/kWh gesondert aus."""
path = "@/docs/services/einsd.md#biogas-tender-settlement"
lang = "en"
link = "EEG-Einspeisung abrechnen →"

[[extra.cards]]
title = "Fakturierung und Hauptbuch"
text = """Abrechnung für Endkunden mit E-Rechnung nach EN 16931 (XRechnung, ZUGFeRD), \
SEPA-Einzug und Rücklastschriften, ein hashverkettetes FI-CA-Hauptbuch mit Periodensiegeln \
nach § 147 AO und Merkle-Inklusionsbeweisen, und die Dokumente selbst — aus deinen Vorlagen \
gerendert und mit Nachweis je Kanal zugestellt."""
path = "@/docs/services/billingd.md"
lang = "en"
link = "billingd · invoicd · accountingd · outputd →"

[[extra.cards]]
title = "Betrieb und Aufsicht"
text = """Im [Desk](@/docs/guide/desk/index.de.md) arbeitest du als Lieferant Anmeldungen in \
Fristreihenfolge ab. Für die Übergabe teilst du den Link zum einzelnen Prozess. Vorschläge \
zu Freigaben, strittigen Rechnungen und geparkten Buchungen prüfst du direkt am Vorgang. \
Hinzu kommen BNetzA-Kennzahlen, ein Kundenportal und 30 beratende Assistenten. Von den 219 MCP-Werkzeugen nutzen die Assistenten nur die für sie freigegebenen Lesefunktionen."""
path = "@/docs/guide/desk/index.md"
lang = "de"
link = "Der Desk →"

[[extra.cards]]
title = "Aus Python testbar"
text = """Mit [makotest](@/docs/reference/makotest.md) nutzt du die Rust-Funktionen der Plattform für BDEW-Prüfziffern, Werktagskalender, Antwortfristen, EDIFACT-Erzeugung und AHB-Prüfung in Python."""
path = "@/docs/reference/makotest.md"
lang = "en"
link = "makotest →"

[[extra.why]]
title = "Du entscheidest über den Versand"
text = "Der Assistent kann eine Antwort vorschlagen. Du prüfst die Belege und entscheidest, ob du sie sendest."

[[extra.why]]
title = "Prüfbar von Grund auf"
text = "ereignisbasierte Prozesse, wiederherstellbarer Zustand, hashverkettetes Hauptbuch mit Periodensiegeln nach § 147 AO."

[[extra.why]]
title = "Die Marktrollen deiner Installation"
text = "makod registriert die Prozesse für die Rollen, die du in deiner Installation aktivierst."

[[extra.why]]
title = "Validierungsbefunde"
text = "Du siehst, welches Feld den Versand verhindert. Bei einem Formatfehler im Eingang nennt makod das betroffene Segment in der APERAK mit Z35."

[[extra.why]]
title = "Fristen, die zueinander passen"
text = "ein BDEW-Werktagskalender, von der APERAK-Uhr bis zum Freigabefenster eines Agenten."

[[extra.faq]]
question = "Was ist MaKo?"
answer = "MaKo steht für Marktkommunikation: den regulierten Datenaustausch zwischen Netzbetreibern, Lieferanten, Messstellenbetreibern und weiteren Marktpartnern im deutschen Strom- und Gasmarkt. Die Bundesnetzagentur legt die Prozesse fest, etwa GPKE, GeLi Gas, WiM und MaBiS. Der BDEW veröffentlicht die EDIFACT-Formate, die über AS4 übertragen werden."

[[extra.faq]]
question = "Welche Marktrollen unterstützt mako?"
answer = "Netzbetreiber, Lieferant und Messstellenbetreiber für Strom und Gas, Energieserviceanbieter, Bilanzkreisverantwortlicher und Einsatzverantwortlicher für Strom sowie Transportkunde für Gas. Eine Installation kann mehrere Rollen bedienen, jede mit eigener Marktpartner-ID."
path = "@/docs/guide/for-utilities.md"
link = "Umfang je Rolle ansehen"

[[extra.faq]]
question = "Welche BDEW-Formatversion verwendet mako?"
answer = "Die am Datum der Nachricht gültige. mako führt die datierten EDI@Energy-Profile nebeneinander, auch die Version zum 1. Oktober 2026. Ein laufender Prozess behält die Formatversion, mit der er begonnen hat."
path = "@/docs/compliance/release-lifecycle.md"
link = "So läuft ein Formatwechsel ab (Englisch)"
lang = "en"

[[extra.faq]]
question = "Kann ich nur den EDIFACT-Validator nutzen?"
answer = "Ja. Der Validator im Browser braucht kein Konto, und deine Nachricht bleibt im Tab. Für Rust gibt es das Crate edi-energy, für Python makotest."
path = "@/validator.md"
link = "Nachricht prüfen"

[[extra.faq]]
question = "Was kostet mako?"
answer = "Nichts. mako ist Open Source unter MIT oder Apache 2.0, ohne Lizenzgebühr und ohne kostenpflichtige Ausgabe. Du betreibst es auf deiner eigenen Infrastruktur."

[[extra.faq]]
question = "Ist mako reif für den produktiven Betrieb?"
answer = "mako ist experimentell und vor Version 1.0: Schnittstellen können sich zwischen Versionen ändern. Teste es mit deinen eigenen Marktpartnern, bevor du es produktiv einsetzt."
path = "@/docs/guide/getting-started.md"
link = "Mit Beispieldaten ausprobieren"

[[extra.faq]]
question = "Wie bindet man ein ERP-System an mako an?"
answer = "Dein ERP ruft REST-Schnittstellen auf, die in OpenAPI beschrieben sind, und empfängt signierte CloudEvents per Webhook. KI-Assistenten lesen dieselben Daten über MCP."
path = "@/docs/guide/custom-service.md"
link = "Integration bauen (Englisch)"
lang = "en"

[[extra.faq]]
question = "Kann ein KI-Agent selbst eine Marktnachricht senden?"
answer = "Nein. Die eingebauten Agenten lesen und schlagen vor. Ein Mensch prüft den Vorschlag und sendet die Antwort."
path = "@/docs/services/agentd.md"
link = "Grenzen der Agenten (Englisch)"
lang = "en"
+++

## In Minuten starten

```bash
# EDIFACT-Übertragungsdatei lesen und prüfen
cargo add edi-energy

# Das ganze System starten, befüllt mit einem Stadtwerk, mit dem Desk
just doctor && just dev

# Aus Python steuern — Generatoren, Simulatoren, pytest-Plugin
pip install makotest
```

[Zur vollständigen Anleitung →](@/docs/guide/getting-started.de.md)

Experimentell, vor 1.0: Schnittstellen können sich zwischen Versionen ändern, und
ein produktiver Betrieb braucht deine eigenen Tests gegen deine eigenen
Marktpartner. Lizenziert unter MIT oder Apache 2.0.
