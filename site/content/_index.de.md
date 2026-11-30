+++
title = "mako"
description = "Open-Source-Plattform in Rust für die deutsche Marktkommunikation: BDEW-EDIFACT, ereignisbasierte MaKo-Prozesse, AS4, Abrechnung und Fakturierung."
template = "home.html"

[extra]
translated_from = "templates/index.html"
source_sha256 = "98633f86517d5f36875c7b48230e432619e444559337c5928b9f9f1b096fdaca"

eyebrow = "Rust · MIT oder Apache-2.0 · BDEW EDI@Energy"
hero_title = "Marktkommunikation und Abrechnung<br>für Strom und Gas."
hero_sub = """Prüfe eine EDIFACT-Nachricht gegen ihr BDEW-Profil. Verfolge einen Lieferantenwechsel von der Anmeldung bis zur Antwort. Im Desk siehst du, welche Regel einen Befund auslöst, und entscheidest, ob du die vorgeschlagene Antwort sendest."""

scope_label = "Umfang"
scope_note = """Welche Prüfidentifikatoren ein Workflow verarbeitet, zeigt dir die [PID-Referenz](@/docs/regulatory/pid-reference.md). Die aktuellen Zahlen findest du auf der [englischen Startseite](@/_index.md)."""

roles_title = "Wer das betreibt"
roles_lead = "Du wählst die Marktrollen für deine Installation. mako registriert deren Prozesse. Cedar-Regeln legen fest, wer die Prozesse einer Rolle lesen darf."

cards_title = "Was du bekommst"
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
meldet MaBiS-Summenzeitreihen und führt Sperraufträge aus."""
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
text = """Bestellt Messwerte über die Wertebestellung nach § 34 MsbG, bietet eigene \
Messprodukte an und rechnet die Leistung gegen das Angebot ab, das das Gegenüber angenommen \
hat."""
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
abbr = "EIV"
name = "Einsatzverantwortlicher"
text = """Erfasst Planungsdaten, Nichtbeanspruchbarkeiten, Stammdaten und Kostenblätter, die über den Kanal des Betreibers versendet werden. Verfolgt die Quittung des Data Providers. Bei einem Abruf gibt eine Person die Rückmeldung frei."""
path = "@/docs/reference/redispatch.md"
lang = "en"
link = "makod — Redispatch-Nachrichten →"

[[extra.cards]]
title = "Protokoll und Prozess"
text = """Alle EDI@Energy-EDIFACT-Typen und die DVGW-Gasformate lesen, prüfen und bauen, und \
jeden gerouteten MaKo-Prozess als ereignisbasierten, wiederholbar abspielbaren Workflow über \
AS4/ebMS3 ausführen — BDEW-AS4-Profil, signiert und verschlüsselt, signierte Quittungen, \
Wiederholung mit Duplikaterkennung."""
path = "@/docs/services/makod.md"
lang = "en"
link = "makod · processd →"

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
text = """Viertelstündliche Messwerte mit Ersatzwerten nach § 60 MsbG und dem \
SMGW-Lebenszyklus; rollenneutrale Netzabrechnung (NNE/MMM/MSB), EEG-/KWKG-Einspeisung und \
MaBiS-Summenzeitreihen — jede Position mit einem Rechenweg, der seine Rechtsgrundlage nennt."""
path = "@/docs/services/edmd.md"
lang = "en"
link = "edmd · netzbilanzd · einsd →"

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
Hinzu kommen BNetzA-Kennzahlen, ein Kundenportal und beratende Assistenten. Kein aktives Manifest gewährt ein schreibendes Werkzeug."""
path = "@/docs/guide/desk/index.md"
lang = "de"
link = "Der Desk →"

[[extra.cards]]
title = "Aus Python testbar"
text = """[makotest](@/docs/reference/makotest.md) bindet denselben Rust-Kern, den die \
Plattform ausführt — BDEW-Prüfziffern, den Werktagskalender, die veröffentlichten \
Antwortfristen, EDIFACT-Bau und AHB-Prüfung —, damit Test und Produktion sich nie darüber \
uneinig sind, was „gültig“ heißt und wann eine Frist abläuft."""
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
text = "NB, LF, MSB und ESA antworten nach den veröffentlichten Entscheidungsbäumen, der BKV übernimmt seinen MaBiS-Teil und der EIV seine Prozesse für Redispatch 2.0. Du aktivierst nur die Rollen deiner Installation."

[[extra.why]]
title = "Validierungsbefunde"
text = "Du siehst, welches Feld den Versand verhindert. Bei einem Formatfehler im Eingang nennt makod das betroffene Segment in der APERAK mit Z35."

[[extra.why]]
title = "Fristen, die zueinander passen"
text = "ein BDEW-Werktagskalender, von der APERAK-Uhr bis zum Freigabefenster eines Agenten."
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
