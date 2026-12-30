+++
title = "Der Desk"
description = "mako Desk, die Oberfläche für den Betrieb: Prozesse nach Geschäftsschlüssel, jede Frist in Berliner Zeit, eine Marktrolle zur Zeit — auf den MCP-Tools der Agenten."
weight = 3

[extra]
translated_from = "content/docs/guide/desk/index.md"
source_sha256 = "d32240edc0a137d198417570f5f1f51cb2d3bf9d6111ebf25ea153afeed348a0"

+++
**mako Desk** ist deine Arbeitsoberfläche im Betrieb. Er liest die MCP-Tools
der Dienste — dieselbe typisierte Leseschnittstelle, die auch die Agenten
erhalten — und stellt dar, was sie antworten. Er rechnet nichts aus, was
entscheidet: Jede Frist, jeder Betrag und jedes Ergebnis auf dem Bildschirm ist
das, was ein Dienst geliefert hat.

Bei aktiver Automatik kann eine Anmeldung nach bestandener Prüfung direkt bestätigt werden. Im Verlauf siehst du die eingegangene Anmeldung (55001) und die ausgehende Bestätigung (55002). Der Desk fragt dich nach einer Entscheidung, wenn der Vorgang zur Freigabe ansteht.

[![Ein Lieferantenwechsel mit eingegangener Anmeldung und automatischer Bestätigung](prozesse-light.png)](prozesse-light.png)
[![Ein Lieferantenwechsel mit eingegangener Anmeldung und automatischer Bestätigung](prozesse-dark.png)](prozesse-dark.png)

## Starten

```sh
just dev
```

startet jeden Dienst, das geseedete Stadtwerk und den Desk mit Hot Reload auf
`http://localhost:5173`; `just dev-ui` startet den Desk allein auf seinen
aufgezeichneten Antworten.

In Produktion ist der Desk das Image `mako-desk` — das statische Bundle auf Port
8080 — hinter [oauth2-proxy](https://oauth2-proxy.github.io/oauth2-proxy/) als
Gateway. Der Browser verwendet einen Origin. Das Gateway meldet dich über OIDC
an und leitet die Anfragen mit deinem Access-Token an die Dienstpfade aus
`desk/deploy/gateway.yaml` weiter. Setze `DESK_OIDC_ISSUER_URL`,
`DESK_OIDC_CLIENT_ID` und `DESK_OIDC_CLIENT_SECRET_FILE` (Pfad zur eingebundenen
Secret-Datei). Hinterlege die erlaubten E-Mail-Domänen, das Cookie-Secret und
die öffentliche Redirect-URL im OAuth2 Proxy. Ein Dienstaufruf nach Ablauf der
Sitzung erhält HTTP 401. Für das Sitzungscookie setzt
`desk/deploy/oauth2-proxy.cfg` Secure, HttpOnly und SameSite=Strict. Beim
Abmelden öffnet der Desk `/oauth2/sign_out`. Wie lange deine Sitzung gilt und
wie du beim Identity-Provider abgemeldet wirst, hängt von der Konfiguration
deines Betriebs ab. [Abmeldung bei OAuth2 Proxy](https://oauth2-proxy.github.io/oauth2-proxy/features/endpoints/#sign-out)

Jeder Dienst prüft dieses Token wie jedes andere, deshalb muss seine
`[oidc] audience` im `aud` des Tokens stehen — über einen Audience-Mapper am
Client des Desks beim Identity-Provider. Kein Client für Kunden bekommt diesen
Mapper, und ein Token ohne Marktrolle weist jede Route ab, die nicht für Kunden
gemacht ist. Was die Person tun darf, entscheidet Cedar; der Desk führt keine eigene Rollenzuordnung. Seine CSP
erlaubt nur das eigene Skript und Stylesheet des Bundles, dazu eine Nonce pro
Anfrage für die Styles, die React Aria einfügt.

Zur Laufzeit liest der Desk eine Datei, `/config.json` neben dem Bundle. Sie
enthält `handbuch`, die Adresse des Betriebshandbuchs, die der
Einstellungs-Link eines Befunds öffnet (Standard
`https://hupe1980.github.io/mako`). Lege deine eigene Datei über
`/usr/share/nginx/html/config.json`, um auf ein Handbuch zu verweisen, das du
selbst betreibst; fehlt die Datei oder ist der Wert keine `https:`- oder
Same-Origin-Adresse, bleibt der Standard.

Das Gateway leitet den Nachweis zur ausgewählten Rechnung mit deinem Token an die Dokumentenausgabe weiter. Für eine Installation mit `shadowReview` aktivierst du außerdem den auskommentierten Eintrag `shadowreview` in `desk/deploy/gateway.yaml` und setzt seine URI auf die isolierte Prüfinstallation. Dort landen das Lesen des Prüflaufs und das Festhalten einer Entscheidung. [Einrichtung des Schattenbetriebs](@/docs/services/processd.md#isolated-shadow-review)

## Ein Prozess über seinen Geschäftsschlüssel

Tippe auf **Prozesse** eine MaLo-ID, MeLo-ID oder Vorgangsnummer ein, oder
drücke irgendwo <kbd>⌘K</kbd> und tippe sie dort: Die Palette bietet an, sie
direkt zu öffnen.

[![Die Befehlspalette bietet an, einen Prozess über seine MaLo-ID zu öffnen](palette-light.png)](palette-light.png)
[![Die Befehlspalette bietet an, einen Prozess über seine MaLo-ID zu öffnen](palette-dark.png)](palette-dark.png)

Ein Schlüssel kann mehrere Prozesse benennen — einen Lieferantenwechsel neben
einer Anfrage/Bestellung. Sie stehen als Reihe von Links über der Seite,
sortiert nach ihrer frühesten offenen Frist, der erste ist geöffnet; Prozesse,
die die Rolle der Person nicht lesen darf, fehlen.

Jede Prozessseite liest sich von oben nach unten gleich:

- **Der Kopf.** Der Pfad zurück zu Prozesse, der Titel so, wie man im Betrieb
  sagt — „Lieferantenwechsel · Strom" — mit dem Zustand aus der
  Prozessüberwachung daneben („läuft", „abgelehnt"), eine Zeile mit den
  Eckdaten (MaLo, PID, die Gegenpartei mit ihrem Namen aus den
  Marktstammdaten, die Prozessfamilie) und rechts groß die nächste offene
  Frist, benannt nach dem, was sie ist.
- **Die Schritte.** Jede Marktnachricht, die der Verlauf aufzeichnet, mit
  Haken; dann, was noch aussteht — eine APERAK, eine CONTRL, die Antwort — für
  jede noch offene Frist; dann das Ende, mit Haken, sobald die
  Prozessüberwachung eines nennt. Der Desk liest keinen Schritt aus dem Namen
  eines Ereignisses.
- **Die Entscheidungsleiste**, nur solange die Prozessüberwachung für diesen
  Prozess eine Freigabe hält: „Wartet auf deine Entscheidung", ihr Grund, der
  Entscheidungsbaum als Quelle und ein Button, **Entscheiden**. Er öffnet
  dieselbe Entscheidung wie in Freigaben und Heute — zum Rückgängigmachen
  gehalten, die Marktnachricht eingeschlossen. Ein Prozess, bei dem nichts zu
  entscheiden ist, hat keine Leiste.
- **Verlauf und Nachweise** links, **Details** rechts — der Workflow und seine
  IDs, die Familie, die MP-ID der Gegenpartei, der Beginn, die Antwortfrist
  mit ihrer Festlegung als Quelle. Sobald eine Geschäftsantwort vorliegt,
  siehst du ihren Antwortcode mit dem Wortlaut des BDEW aus der
  Liste, die die Antwort genannt hat, und diese Liste als Quelle; zu einem
  Code, für den der Katalog keinen Wortlaut hat, steht die Liste ohne
  Bedeutung.

Die **Nachweise** sind eine Kette: jede Nachricht des Prozesses eine Zeile, mit
Haken, Zeit und Dokumentnummer, wenn der Verlauf sie aufzeichnet; eine APERAK,
die die Prozessüberwachung mit einem Fehlercode erfasst hat, ist eine Zeile mit
Warnung, ohne Haken; und jede Nachricht, auf die eine offene Frist noch wartet,
ist eine offene Zeile mit ihrer Frist-Uhr. Eine fehlende APERAK ist die Zeile
ohne Haken.

**Stand** — der Regler über dem Verlauf — zeigt den Prozess, wie er zu einem
seiner aufgezeichneten Ereignisse stand: Verlauf, Schritte und Nachweise bis zu
diesem Ereignis, darüber „Stand zu 03.11.2026, 11:12". Die jetzt offenen
Fristen fehlen in einem früheren Stand, weil sie über ihn nichts sagen. Es ist
derselbe Lesezugriff, nur mit weniger Zeilen.

Sein **Verlauf** fädelt die Marktnachrichten auf: Empfangene links, gesendete
rechts, jede mit PID, Berliner Zeit und Dokumentnummer.

- Die Überschrift nennt die Rolle, in der der Prozess läuft: „als Lieferant".
  Eine Nachricht zwischen zwei deiner eigenen Rollen, etwa die Rechnung des
  eigenen NB an den eigenen LF, trägt „im Haus".
- Eine Antwort nennt ihren Code und den Wortlaut des BDEW („A02 — Marktlokation …
  nimmt nicht an der Marktkommunikation teil"). Veröffentlicht die Liste keinen
  Wortlaut für den Code, nennt die Zeile die Liste.
- Schritte zwischen zwei Nachrichten falten sich in eine ruhige Zeile
  („2 interne Schritte").
- Offene Fristen schließen den Verlauf ab, jede benannt nach dem, was sie ist:
  eine „Eingangsbestätigung (APERAK)", eine „Syntaxquittung (CONTRL)" oder eine
  „Frist des Prozesses".
- Unter jedem Schritt steht, wer ihn verursacht hat: „automatisch", „von einer
  Person" oder, in der Farbe des Assistenten, „freigegeben, Vorschlag
  unverändert" oder „freigegeben, Vorschlag geändert".

Die **Frist-Uhr** zeigt, wie weit eine Frist entfernt ist: schlicht, solange sie
weit weg ist, bernsteinfarben innerhalb eines Tages, rot innerhalb von zwei
Stunden und sobald sie abgelaufen ist — getönter Text, nie ein voller Badge;
Bernstein heißt nur, dass eine Frist nahe ist. Die Zeit daneben ist Berliner
Zeit; Hover oder Fokus zeigt den Zeitpunkt in UTC, so wie er auf der Leitung
steht.

Ein Schlüssel ohne Prozess bekommt einen Satz zum Ablehnungscode der
Marktkommunikation und einen Weg weiter — „Neue Suche"; der eigene Text des
Dienstes wartet unter „Details":

[![Die Antwort für einen Schlüssel, der keinen Prozess benennt](refusal-light.png)](refusal-light.png)
[![Die Antwort für einen Schlüssel, der keinen Prozess benennt](refusal-dark.png)](refusal-dark.png)

## Den Assistenten fragen

Unter einem Kunden, den Prozessen einer MaLo und einer Freigabe fragt der Desk
den Assistenten — tippe eine Frage, nimm einen Vorschlag oder drücke
<kbd>⌘J</kbd>. Er liest dieselben Dienste wie der Bildschirm und nennt das
Modell, das antwortet. Die Antwort beginnt mit „KI-generiert." („AI-generated."
auf Englisch); der Assistent liest und handelt nie.

**Die Spur.** Jeder Lesevorgang des Assistenten erscheint unter der Frage als
nummerierte Zeile, sobald agentd ihn journalisiert — „Verlauf gelesen · Prozess
43991093" mit seinem Quellen-Chip —, während unter der Frage eine Haarlinie
läuft. Ein Lesevorgang, dessen Quelle du nicht sehen darfst, bleibt stehen,
markiert „Quelle für dich verborgen"; ein Aufruf, den ein Stopp verhindert hat,
bleibt gedämpft stehen, markiert „nicht beantwortet".

[![Fragen, während der Assistent liest: vier nummerierte Lesevorgänge mit ihren Quellen-Chips, die Haarlinie darüber, Stoppen an der Stelle von Fragen](fragen-live-light.png)](fragen-live-light.png)
[![Fragen, während der Assistent liest: vier nummerierte Lesevorgänge mit ihren Quellen-Chips, die Haarlinie darüber, Stoppen an der Stelle von Fragen](fragen-live-dark.png)](fragen-live-dark.png)

Steht die Antwort, faltet sich die Spur zu „4 Quellen gelesen ▸" — die
Lesevorgänge, deren Quelle du sehen darfst —, und ein Klick darauf öffnet sie
wieder. Bricht die Verbindung ab, setzt der Stream dort fort, wo er abbrach,
ohne eine Zeile zu wiederholen.

**Stoppen.** Während der Assistent liest, wird „Fragen" an derselben Stelle zu
**Stoppen**, und auch <kbd>esc</kbd> stoppt — außer wenn ein Dialog, ein Popover
oder ⌘K offen ist; dann schließt <kbd>esc</kbd> zuerst diesen. agentd beendet
den Lauf beim nächsten Schritt, es wird also nichts mehr dafür verbraucht; die
bereits gemachten Lesevorgänge bleiben stehen, jeder markiert „abgebrochen".
Stoppen ist immer sicher: Der Assistent sendet nie, ein gestoppter Lauf
hinterlässt also keine halbe Entscheidung. Nur wer gefragt hat, kann einen Lauf
hier stoppen.

**Die Belege.** Jeder Satz trägt die Nummern der Spurzeilen, auf denen er
beruht. Fokussierst du eine Nummer oder fährst darüber, wird jede Zeile auf dem
Bildschirm umrandet, die zeigt, was dieser Lesevorgang geliefert hat — etwa der
Verlauf des gelesenen Prozesses —, und <kbd>↵</kbd> darauf öffnet die Spur an
dieser Zeile.

[![Die Antwort unter ihrem gefalteten Beleg „4 Quellen gelesen ▸", Quellenangabe 2 fokussiert und der gelesene Verlauf darunter umrandet](fragen-light.png)](fragen-light.png)
[![Die Antwort unter ihrem gefalteten Beleg „4 Quellen gelesen ▸", Quellenangabe 2 fokussiert und der gelesene Verlauf darunter umrandet](fragen-dark.png)](fragen-dark.png)

**Der Lauf kommt mit.** Verlässt du die Seite, während der Assistent liest,
fährt die Frage als Pille in der oberen Leiste mit, mit ihrem jüngsten
Lesevorgang zuerst, und zeigt „Antwort bereit", sobald sie beantwortet ist. Ein
Klick auf die Pille führt zurück zur Frage; hast du die Antwort dort gesehen,
verschwindet die Pille.

[![Heute mit der Pille der Frage in der oberen Leiste, die ihren jüngsten Lesevorgang zeigt](pille-light.png)](pille-light.png)
[![Heute mit der Pille der Frage in der oberen Leiste, die ihren jüngsten Lesevorgang zeigt](pille-dark.png)](pille-dark.png)

Er antwortet in höchstens fünf Sätzen, jeder mit dem Lesevorgang, auf dem er
beruht, und jeder wird geprüft, bevor er erscheint: Jede MaLo-ID, jedes Datum,
jede Uhrzeit und jeder Betrag darin muss in der Antwort dieses Lesevorgangs
vorkommen. Ein Satz, bei dem das nicht so ist, wird als **nicht belegt**
markiert — typischerweise eine Zahl, die das Modell selbst errechnet hat, etwa
„noch 25 Stunden". Die Prüfung sagt, dass die Zahlen in dem stehen, was er
gelesen hat, nicht, dass seine Schlussfolgerung stimmt.

Findet er keine Antwort, fragt „Nochmal fragen" erneut. Läuft der Assistent
nicht, wird das Panel nicht gezeigt, und der Rest des Desks funktioniert wie
gewohnt. Wo der Stream von agentd nicht gelesen werden kann, liest das Panel
die Antwort, sobald der Lauf abgeschlossen ist, listet darunter die gelesenen
Dienste („Gelesen: …") und sagt, warum, falls agentd ablehnt.

Was ein Skill von sich aus bemerkt hat — eine verstrichene Frist, eine
steckengebliebene Anmeldung —, kommt als **Hinweis**: in Heute unter dem
Eintrag, den er betrifft, und unterhalb der Arbeit auf dem Überblick, einem
Prozess und einem Kunden, gefaltet auf eine Zeile („1 Hinweis"), die sich auf
Klick öffnet, in den eigenen Worten des Skills (ein vom Modell geschriebener
beginnt mit „KI-generiert."). Einen Skill kannst du mit einem Klick
stummschalten und mit einem wieder einblenden; das Stummschalten gilt für
diesen Browser und löscht nichts.

**Assistent** in der Seitenleiste ist der Beipackzettel jedes Skills, gelesen
aus der geprüften Beschreibung, mit der agentd ihn ausführt: wofür er da ist, ob
er hier aktiv ist, was ihn startet — eine Frage oder ein Ereignis —, welches
Modell er nutzt oder dass er keines nutzt, und welche Dienste er lesen darf,
mit der Begründung jedes Tools beim Hovern. Jeder Skill liest nur: Keiner kann
eine Marktnachricht senden, buchen oder Stammdaten ändern.

Die Karte jedes aktiven Skills trägt außerdem seine Bilanz der letzten 30 Tage,
so wie agentd sie zählt: wie viele Läufe er hatte, wie oft eine Person seine
Antwort „hilfreich" fand und was aus seinen Vorschlägen wurde —
**übernommen** (wie vorgeschlagen gesendet), **angepasst** (vor dem Senden
geändert) und **verworfen**. Ein Anteil erscheint erst ab fünf Bewertungen;
darunter nennt die Karte nur die Anzahl („2 Bewertungen"), und ein Skill, den
noch niemand bewertet hat, sagt „Noch keine Bewertungen", nie 0 %. Die Bilanz
hilft dir, einen Vorschlag einzuschätzen; sie entscheidet nie über einen.

[![Die Seite Assistent: eine Karte pro Skill](assistent-light.png)](assistent-light.png)
[![Die Seite Assistent: eine Karte pro Skill](assistent-dark.png)](assistent-dark.png)

## Freigaben

Öffnest du die MaLo einer Freigabe, siehst du den zugehörigen Prozess. Fehlt
eine verlinkte Freigabe in der angezeigten Liste, wähle eine offene Freigabe.
Bei einer Tranche siehst du, welchen Anteil oder welche Zuordnung du prüfen sollst. Unter **Details** findest du den ursprünglichen Befund.

Manche Antworten sendet die Prozessüberwachung nicht von sich aus: eine
Anmeldung eines verbundenen Lieferanten, die für eine Person zurückgehalten
wird, oder ein Fall, den ihr Entscheidungsbaum nicht klären konnte.
**Freigaben** listet sie für die Rolle, die du gerade trägst, die früheste
Frist zuerst; die Seitenleiste zeigt, wie viele warten. In einer langen Liste
blätterst du seitenweise oder suchst nach der MaLo-ID.

Bevor du entscheidest, zeigt die Freigabe, was das Freigeben senden würde:
Die Prozessüberwachung probt die Entscheidung, und die Marktkommunikation
stellt die Nachricht mit ihren AHB-Namen dar — oder sagt, dass sie sie nicht
vorab darstellen kann, und zeigt stattdessen den Inhalt. Die Freigabe nennt
diesen Inhalt mit seinem Hash, sodass nie eine Entscheidung für einen Inhalt
gesendet wird, den du nicht gesehen hast. Wo die Marktkommunikation die
Nachricht nicht darstellen kann, wird der Vorschlag des Assistenten nicht
unverändert übernommen — du entscheidest selbst —, und die Prozessüberwachung
lehnt eine Entscheidung ab, die ihre Prüfung nicht bestanden hat; die Freigabe
sagt das in Worten, mit der Regel, gegen die sie verstößt.

Jede beginnt mit ihrem Grund und ihrer Frist. Eine zurückgehaltene Antwort
sagt, welchen Antwortcode sie senden wird; eine offene fragt dich nach dem
Code, und das Formular bietet nur die Codes an, die ihr Entscheidungsbaum
definiert, jeden mit seinem veröffentlichten Wortlaut. Eine E/G-Bestätigung,
deren Bilanzkreis, Versorgungsart oder Abrechnungsintervall die
Prozessüberwachung nicht auflösen konnte, fragt neben dem Code nach jedem davon
und bietet die Werte an, die processd für ihr Segment listet; gesendet wird
erst, wenn sie angegeben sind. Der Verlauf des Prozesses steht daneben. Jede
Entscheidung sendet eine Marktnachricht; was sie sendet, steht neben dem
Button, die Entscheidung wird fünf Sekunden gehalten, bevor sie rausgeht (siehe
[Eine Entscheidung zurücknehmen](#eine-entscheidung-zurucknehmen)), und sie
wird unter deinem Namen protokolliert.

<kbd>J</kbd> und <kbd>K</kbd> gehen durch die Liste, <kbd>A</kbd> wählt
Freigeben und <kbd>R</kbd> Ablehnen; <kbd>↵</kbd> auf dem Button sendet —
gehalten, nie mit Rückfrage. Hat eine Kollegin oder ein Kollege dieselbe
Freigabe zuerst entschieden, sagt der Desk, wer und wann, und deine wird nicht
gesendet. Jede andere Ablehnung erscheint in den eigenen Worten der
Prozessüberwachung; eine, die ihre Policy ausspricht, steht dort, wo die
Bedienelemente waren, bis der Tab geschlossen wird.

Der Assistent schlägt für jede Freigabe eine Entscheidung vor, sobald sie in
die Warteschlange kommt — eine Aktion, einen Code und einen Satz zur
Begründung, markiert „KI-generiert." und geprüft wie jeder Satz, den er
schreibt. Der Vorschlag steht oben in der Entscheidung; <kbd>U</kbd> oder „In
die Entscheidung übernehmen" füllt das Formular aus und sendet nichts. Wo er
noch keinen vorgeschlagen hat, frag ihn „Was schlägst du vor?". Ob du einen
Vorschlag unverändert gesendet, geändert oder verworfen hast, wird neben dem
Lauf des Assistenten festgehalten, und jede Vorschlagskarte endet mit dieser
Bilanz: „In 30 Tagen: 14 von 17 Vorschlägen übernommen" (ab fünf entschiedenen
Vorschlägen; darunter nur die Anzahl).

[![Eine Freigabe mit dem Vorschlag des Assistenten im Formular, nicht gesendet](freigaben-light.png)](freigaben-light.png)
[![Eine Freigabe mit dem Vorschlag des Assistenten im Formular, nicht gesendet](freigaben-dark.png)](freigaben-dark.png)

## Eine Entscheidung zurücknehmen

Jede Entscheidung — eine Freigabe, ein Rechnungsdisput, eine zurückgehaltene
Rechnung, eine geparkte Buchung, „Hilfreich?" unter einer Antwort, „Verwerfen"
bei einem Vorschlag — erscheint sofort und verlässt den Browser fünf Sekunden
später, in ihrer Ansicht genauso wie in ⌘K. Keine fragt nach einer Bestätigung,
auch nicht eine Marktnachricht. Bis sie rausgeht, zählt ein Ring an ihrem
Eintrag die Haltezeit herunter, ein Toast bietet „Rückgängig" an, und
<kbd>⌘Z</kbd> nimmt die jüngste zurück; es wurde nichts gesendet, also muss
nichts rückabgewickelt werden. Schließt du den Tab, wird gesendet, was noch
gehalten wird. Eine Ablehnung nach der Haltezeit steht in den Worten des
Dienstes am Eintrag, mit dem Formular so, wie du es gesendet hast.

[![Eine gehaltene Freigabe: der Ring am Eintrag neben seiner Frist, der Toast „Freigabe erteilt — Rückgängig ⌘Z"](gehalten-light.png)](gehalten-light.png)
[![Eine gehaltene Freigabe: der Ring am Eintrag neben seiner Frist, der Toast „Freigabe erteilt — Rückgängig ⌘Z"](gehalten-dark.png)](gehalten-dark.png)

## Handeln aus ⌘K

<kbd>⌘K</kbd> entscheidet, was es findet, ohne die Ansicht zu öffnen. Tippe die
Kennung einer offenen Entscheidung — eine MaLo, einen Prozess, eine Freigabe,
eine Rechnungsnummer, einen Beleg —, und die Palette listet unter
**Entscheiden** die Freigaben, Rechnungsdispute, Prüfposten und geparkten
Buchungen, die sie benennt, unter denen, die Heute für die getragene Rolle
listet. Auf einer fokussierten Heute-Zeile oder mit ausgewählter Freigabe
gedrückt, öffnet ⌘K die Aktionen dieses Eintrags. Mit **Alle Befehle** suchst du wieder im gesamten Desk.

Ein Eintrag listet genau die Aktionen, die der Desk für ihn anbietet, wie seine
Ansicht: Freigeben und Ablehnen bei einer Freigabe, Beilegen und — solange die
Ablehnung nicht rausgegangen ist — Ablehnung senden bei einem Rechnungsdisput,
Freigeben oder Geprüft bei einem Prüfposten, Neu buchen und Verwerfen bei einer
geparkten Buchung. Tippen filtert sie; <kbd>↵</kbd> wählt die erste,
<kbd>⌘↵</kbd> die zweite, die Pfeiltasten jede; <kbd>esc</kbd> geht einen
Schritt zurück. Eine Aktion, die der Dienst dir in dieser Sitzung abgelehnt
hat, steht in seinen Worten da und ist nicht wählbar. ⌘K liest keinen freien
Text in eine Aktion: Eine Frage geht an den Assistenten.

Wählst du eine Aktion, öffnen sich ihre Parameter in der Palette, nie in einem
Dialog, mit der Frist daneben: der Antwortcode als Auswahl der Codes, die ihr
Entscheidungsbaum veröffentlicht, jeder mit dem Wortlaut, den die
Prozessüberwachung liefert, die Angaben, die eine Freigabe noch braucht, und
die Bemerkung, der Grund oder das Buchungsdatum. Ein ablehnendes Verb ist rot
gezeichnet und fragt nichts weiter. <kbd>↵</kbd> hält die Entscheidung und
schließt die Palette auf den Eintrag — die Freigabe in **Freigaben**, alles
andere in **Heute** —, wo ein Ring die Haltezeit herunterzählt; <kbd>⌘Z</kbd>
nimmt sie zurück, bevor etwas gesendet wurde. Die Anfrage ist dieselbe, die die
eigene Ansicht des Eintrags sendet. Lehnt der Dienst sie nach der Haltezeit ab,
stehen seine Worte am Eintrag.

Wartet ein Vorschlag des Assistenten, trägt die vorgeschlagene Aktion
„Vorschlag", und sie zu wählen füllt aus, was der Vorschlag nennt — den Code,
das Datum, den Grund —, getönt und markiert durch eine Karte, die mit
„KI-generiert." beginnt, die Begründung nennt und mit der 30-Tage-Bilanz des
Assistenten endet. <kbd>Tab</kbd> behält den Vorschlag und geht weiter; Tippen
ersetzt ihn, und die Markierung verschwindet, sobald du änderst, was er
ausgefüllt hat. Eine Bemerkung wird nie ausgefüllt: Sie wird als deine Worte
protokolliert. Ein Prüfposten hat nie einen Vorschlag, und wartet keiner,
öffnen sich die Felder leer. Ob du den Vorschlag unverändert gesendet oder
geändert hast, wird neben dem Lauf des Assistenten festgehalten, wie in den
Ansichten.

[![Die Parameter von ⌘K für Freigeben: Antwortcode A51 ausgefüllt und markiert, die Karte des Assistenten mit Begründung und 30-Tage-Bilanz](palette-aktion-light.png)](palette-aktion-light.png)
[![Die Parameter von ⌘K für Freigeben: Antwortcode A51 ausgefüllt und markiert, die Karte des Assistenten mit Begründung und 30-Tage-Bilanz](palette-aktion-dark.png)](palette-aktion-dark.png)

## Überblick

Ein paar Zahlen pro Rolle für die Person, die für sie verantwortlich ist —
jede so, wie ihr Dienst sie liefert, nie eine Summe, die der Desk errechnet,
und jede Kachel öffnet die Liste, die sie zählt. Eine Kachel wird nur dort rot,
wo der Dienst eine Überschreitung markiert; eine Zahl, die der Dienst gedeckelt
hat, erscheint als Untergrenze („500+").

**Fristen überschritten** zeigt offene Prozesse mit erfasster, überschrittener Antwortfrist, die älteste zuerst. Wähle eine Zeile, um Verlauf und Fundstelle zu sehen. **Prozessakte öffnen** führt dich direkt zu diesem Prozess. Das funktioniert auch mit einem geteilten Link, wenn der Prozess die Liste verlassen hat. Mit <kbd>↑</kbd> und <kbd>↓</kbd> wählst du die Zeile, mit <kbd>↵</kbd> öffnest du die Details. <kbd>esc</kbd> oder **Zurück zur Liste** führt dich zurück.

**Dead Letters** (Netz) zählt jede Nachricht, die die Marktkommunikation nicht
annehmen oder zustellen konnte, und listet die jüngsten. Unter **Details**
findest du die Diagnose und den Code des Dienstes. Der Lieferant sieht
außerdem **Rechnungsprüfung**, **Rechnungsdispute** und **Geparkte Buchungen**,
die Messstelle **Ableseaufträge überfällig** — jeweils derselbe Lesevorgang wie
ihre Zeile in Heute, die ein Klick öffnet.

**Ohne Eingriff · PID 55001** (die Messstelle: 55039) zählt, wie viele
Prozesse dieser PID in diesem Monat ohne eine Person unter ihren Akteuren
geendet haben, von allen beendeten — die Zählung von processd, der Anteil erst
ab 20 beendeten Prozessen und darunter die Definition von processd.

Jede Rolle sieht **Assistent**: den Anteil der Antworten des Desk-Assistenten,
die Personen in den letzten 30 Tagen „hilfreich" fanden — das Verhältnis der
beiden Zählungen von agentd, und erst ab fünf Bewertungen; darunter die
Anzahl —, mit dem, was aus seinen Vorschlägen wurde, darunter. Die Kachel
öffnet den Beipackzettel.

[![Der Überblick](ueberblick-light.png)](ueberblick-light.png)
[![Der Überblick](ueberblick-dark.png)](ueberblick-dark.png)
[![Überfällige Prozesse](fristen-light.png)](fristen-light.png)
[![Überfällige Prozesse](fristen-dark.png)](fristen-dark.png)
[![Überfällige Prozesse, auf Englisch](fristen-englisch-light.png)](fristen-englisch-light.png)
[![Überfällige Prozesse, auf Englisch](fristen-englisch-dark.png)](fristen-englisch-dark.png)

## Heute

Unter **Heute** siehst du die offenen Aufgaben, die deine Rolle abgerufen hat.

Grenze die Liste über die Quelle ein. Sind mehr als 100 Einträge geladen,
blätterst du mit **Weiter** und **Zurück**. Der Link enthält Quelle und Seite.
Der angezeigte Bereich zählt die geladenen Einträge. Den Umfang jeder Quelle
siehst du im Arbeitsvorrat.

Öffne als Lieferant **Arbeitsvorrat → Anmeldungen**. Mit **Weiter** lädst du bis zu 50 weitere Prozesse in Fristreihenfolge. Ein Lesezeichen setzt die Liste an derselben Stelle fort. Aus dem Prozess kommst du mit der Zurück-Taste des Browsers zur Liste. **Zum Anfang** zeigt neue Eingänge mit früherer Frist. Abgeschlossene Prozesse verschwinden aus der Liste.

Jeder Eintrag ist etwas, das ein Dienst für diese Rolle offen hält:

| Rolle | Was Heute listet |
|---|---|
| Netz | Freigaben, Klärfälle, Sperraufträge und Stornierungen, die auf deine Antwort warten, Feldaufträge zum Planen, Melden oder Klären, empfangene Rechnungen, die an einem offenen Prüfschritt gehalten werden, Korrekturbedarf nach einer negativen Prüfmitteilung |
| Lieferant | Anmeldungen, die auf den Netzbetreiber warten, Freigaben, Klärfälle, bestrittene Rechnungen, empfangene Rechnungen, die an einem offenen Prüfschritt gehalten werden, zur Prüfung zurückgehaltene Rechnungen, Buchungen, die das Hauptbuch abgelehnt hat, noch nicht gesendete Anmeldungen, fällige Mahnungen, noch nicht abgerechnete Zeiträume — jeder mit dem Grund in Worten, seinem Fälligkeitstag und den Tagen, die die Abrechnung zählt |
| Messstelle | Freigaben, Klärfälle, Feldaufträge zum Planen, Melden oder Klären, überfällige Ableseaufträge |
| Energieservice | Freigaben, Klärfälle, empfangene Rechnungen, die an einem offenen Prüfschritt gehalten werden |

Die Liste ist in Bänder gegliedert — **Überfällig**, **Heute**, **Nächste 7
Tage**, **Später**, **Ohne Frist** — nach der Frist, die jeder Dienst geliefert
hat; der Desk errechnet keine. In der gemischten Liste steht die Aufgabe zuerst. Unter
**Anmeldungen** steht der Kunde oder die MaLo am Anfang der Zeile. Auf kleinen
Bildschirmen steht die Frist darunter. Einen Zustand oder eine Prozessfamilie, die ein Dienst liefert, nennt
der Desk in seinen eigenen Worten („läuft", „GPKE"), nie als Code; ein
überfälliger Prozess öffnet in **Fristen**, wo seine Fundstelle steht. Ein
Hinweis, der einen Prozess benennt, steht nur unter der Zeile dieses Prozesses.
Die Abschnittsköpfe bleiben beim Scrollen sichtbar.

Eine Freigabe wird dort entschieden, wo sie steht: <kbd>↵</kbd> öffnet die
Entscheidung unter der Zeile — <kbd>A</kbd> oder <kbd>R</kbd>, der Code, das
Senden, gehalten zum Rückgängigmachen —, und Heute bleibt auf dem Bildschirm.
Der Vorschlag des Assistenten wartet unter der Zeile; <kbd>U</kbd> öffnet die
Entscheidung mit übernommenem Vorschlag, nicht gesendet.

Eine bestrittene Rechnung wird ebenfalls dort entschieden. Ihre Zeile nennt den
Rechnungssteller so, wie das Marktstammdatenregister ihn führt, mit der
Rechnungsnummer darunter, und die Entscheidung listet die Befunde der Prüfung
mit ihren deutschen Namen. **Beilegen** schließt den Disput mit deiner
Bemerkung und sendet nichts, wird also fünf Sekunden hinter „Rückgängig"
gehalten; solange die Ablehnung (REMADV) nicht rausgegangen ist, sendet
**Ablehnung senden** sie, gehalten dieselben fünf Sekunden. Der Assistent
schlägt eines von beiden vor, mit dem Befund, auf dem der Vorschlag beruht, und
„nicht belegt", wenn die gelesenen Befunde ihn nicht nennen.

Eine empfangene Rechnung, deren Entscheidungsbaum an einem Prüfschritt stehen
blieb, den kein Datensatz beantwortet, ist **gehalten**: Es ging keine Antwort
raus, und ihre Zeile, fällig zum Zahlungsziel, nennt den Rechnungssteller und
den ersten offenen Schritt. Die Entscheidung listet jeden offenen Schritt; für
Prüfschritt 310, 320 und 330 je Position und für 80 bietet sie die beiden
Antworten in Worten an, mit einer Pflicht-Begründung — **Feststellen** —, und
wo eine Leistung der Bestellung der Rechnung offen ist, wählt <kbd>R</kbd>
**Leistungsnachweis** für die Bestellung, ihre Artikel-ID und den Zeitraum. Ein
Schritt, der einen Datensatz statt einer Beurteilung braucht, wird benannt, nie
erfragt. Jede Antwort wird zum Rückgängigmachen gehalten; danach prüft der
Rechnungseingang die Rechnung erneut, und mit ihr jede Rechnung, die an dieser
Bestellung gehalten wird.

Auch eine Rechnung, die die Risikoprüfung der Abrechnung beiseitegelegt hat,
wird an Ort und Stelle entschieden: Eine **zurückgehaltene** wird freigegeben —
und damit ausgestellt —, und eine **in Prüfung** ist bereits rausgegangen,
deshalb nimmt **Geprüft** sie von der Liste; jede wird zum Rückgängigmachen
gehalten. Der Assistent schlägt keine von beiden vor — die Befunde der
Risikoprüfung sind die Belege, aufgelistet in der Entscheidung.

Eine Buchung, die das Hauptbuch der Kundenkonten endgültig abgelehnt hat — ein
versiegelter Monat, ein noch nicht eröffnetes Konto —, ist eine **geparkte
Buchung**: Ihre Zeile nennt den Kunden, den Betrag und die Ablehnung, die
Entscheidung sagt, was zu tun ist. **Neu buchen** bucht sie zu dem Datum, das du
eingibst, vorbelegt mit dem ersten offenen Tag, wo das Hauptbuch einen nennt;
**Verwerfen** verwirft sie mit dem Grund, den du angibst. Beides ist nach dem
Senden endgültig und wird unter deinem Namen protokolliert; jede wird zum
Rückgängigmachen gehalten und fragt nichts weiter, und eine Ablehnung erscheint
in den Worten des Hauptbuchs.

Der Assistent schlägt eines von beiden vor, mit dem Lesevorgang, auf dem der
Vorschlag beruht: **Verwerfen**, wenn das Konto des Kunden bereits denselben
Beleg und Betrag trägt — der Grund nennt diese Buchung —, sonst **Neu buchen**
zum ersten offenen Tag. Öffnest du die Entscheidung, wird der Vorschlag
übernommen, markiert als der des Assistenten; gebucht wird erst, wenn du ihn
sendest und seine Haltezeit endet. Wo die Lesevorgänge es nicht klären, wird
kein Vorschlag gezeigt.

Ein Korrekturbedarf hat keine eigene Ansicht: Mit <kbd>↵</kbd> liest du den
nächsten Schritt unter der Zeile.

Ein **Klärfall** bündelt die Meldungen eines Mandanten zur selben Nachricht
desselben Marktpartners. Du siehst die hinterlegte Ursache, die vorgeschlagene
Aktion und wie oft der Fall aufgetreten ist. Eine APERAK, ein Dead Letter oder
eine versäumte Frist können einen Fall eröffnen. Öffne die Zeile, um die
zuständige Marktrolle zu sehen und den nächsten Schritt zu wählen.
**Klärfälle** listet jeden offenen Fall. **Häufigste Ursachen** darüber fasst
sie nach Marktpartner und Ursache zusammen: Wähle eine Gruppe, um nur ihre
Fälle zu sehen.

Im **Überblick** zählt „Ohne Eingriff" die Prozesse einer PID, die in diesem
Monat ohne den Handgriff einer Person endeten, so wie die Prozessüberwachung
sie zählt: „3 von 13" unter 20 beendeten Prozessen, ab 20 ihr Anteil, ihre
Definition auf der Kachel.

[![Eine bestrittene Rechnung, in Heute entschieden: ihr Befund, der darauf beruhende Vorschlag des Assistenten, Beilegen und Ablehnung senden](heute-disput-light.png)](heute-disput-light.png)
[![Eine bestrittene Rechnung, in Heute entschieden: ihr Befund, der darauf beruhende Vorschlag des Assistenten, Beilegen und Ablehnung senden](heute-disput-dark.png)](heute-disput-dark.png)

Der Assistent arbeitet in derselben Liste. Sein Hinweis zu einer MaLo oder
einem Prozess steht unter diesem Eintrag, „Hilfreich?" daneben, solange der
Eintrag den Fokus hat; einer, den kein Eintrag trägt, ist ein eigener Eintrag.
<kbd>J</kbd> und <kbd>K</kbd> oder die Pfeiltasten bewegen, <kbd>↵</kbd>
öffnet, und <kbd>⌘J</kbd> fragt den Assistenten nach dem Eintrag, auf dem du
stehst.

**Warum?** — <kbd>?</kbd> auf der ausgewählten Zeile oder ihr kleiner Button —
fragt den Assistenten „Warum steht das auf meiner Liste, und was entscheidet
es?" und antwortet unter dem Eintrag, mit derselben Spur und denselben
geprüften Sätzen; <kbd>?</kbd> blendet die Antwort wieder aus, <kbd>esc</kbd>
stoppt sie. Angeboten wird es dort, wo der Assistent den Datensatz liest, der
den Eintrag auf die Liste gebracht hat — eine Freigabe, einen Prozess, eine
Anmeldung, einen Rechnungsdisput, eine geparkte Buchung, einen Kunden, einen
Hinweis —, und nicht bei einem Korrekturbedarf, einem überfälligen
Ableseauftrag oder einer Rechnung in Prüfung, deren Quellen er nicht liest.
Solange der Assistent nicht erreichbar ist, wird „Warum?" nicht angeboten.

Über den Bändern gibt der **Arbeitsvorrat** jeder Quelle der Rolle eine Zeile:
ihre Anzahl und — solange der Dienst die ganze Liste geliefert hat — den Tag
ihres ältesten Eintrags („älteste vom 22.09.2026"). Eine Quelle, bei der nichts
offen ist, behält ihre Zeile mit „0"; eine Quelle, die nicht geantwortet hat,
sagt das in ihrer Zeile und zeigt keine Zahl, denn nicht erreichbar ist nicht
null — und ein einzelner unerreichbarer Dienst leert Heute nie. Eine Zeile
öffnet die eigene Ansicht der Quelle (Freigaben, Fristen) oder beschränkt
Heute auf diese Quelle. Als Lieferant steht oben auf der Seite eine **Lage**-Zeile mit dem,
was die Liste nicht sagen kann — die Gesamtzahlen der Dienste über ihre Seite
hinaus, kein Modell darin —, und sie fehlt, wenn sie nur die Liste wiederholen
würde.

[![Heute als Lieferant: die Lage, dann die Einträge in Frist-Bändern, ein Hinweis des Assistenten unter dem Eintrag, den er betrifft](heute-light.png)](heute-light.png)
[![Heute als Lieferant: die Lage, dann die Einträge in Frist-Bändern, ein Hinweis des Assistenten unter dem Eintrag, den er betrifft](heute-dark.png)](heute-dark.png)

Als Lieferant siehst du unter **Offene Abrechnungen**, ob die Vertragsverwaltung die abzurechnenden Komponenten ermitteln konnte. Öffne **Laufdetails** für Quelle, Suchfenster des Lieferendes, Laufzeiten und nächsten geplanten Versuch. Ein erfolgreicher Lauf mit leerer Liste meldet ausdrücklich, dass er keine Komponenten gefunden hat. Bei einem Ausfall bleibt der Umfang unbekannt. Erfasste offene Zeiträume bleiben mit dem jeweiligen Lieferanten sichtbar, auch wenn MaLo und Daten übereinstimmen. Im **Überblick** siehst du je Lieferant, wie viele Rechnungen pünktlich und wie viele verspätet ausgestellt wurden.

## Eine Marktlokation: Versorgung, Messung, Konto

Jede MaLo auf einer Prozessseite öffnet ihre **Lokation**-Seite, gelesen über
die REST-API der Dienste — dieselbe dokumentierte API, die ein Integrator
nutzt:

- **Versorgung** — ein Band je Zustand, den die Marktstammdaten geführt
  haben, der älteste zuerst: beliefert, Grund- oder Ersatzversorgung,
  unbeliefert, jedes mit seinen Daten und dem Lieferanten, eine angekündigte
  Zuordnung gestrichelt.
- **Messkonzept** — das Lokationsbündel für heute, gezeichnet: oben die
  Marktlokation, darunter ihre Messlokationen mit ihren Zählern, darunter
  Netzlokation und Ressourcen, eine Linie je Zuordnung, dazu der
  Lokationsbündelcode und der Tag, für den es aufgelöst ist. Zwei Codes in
  einem Bündel werden als Widerspruch genannt.
- **Messwerte** — ein Band der letzten 30 Tage, eine Zelle je Tag, so wie der
  Messwertdienst ihn nennt (gemessen, Ersatzwert, korrigiert, fehlt), dann
  der Lastgang der letzten sieben Tage.
- **Konto** (Lieferant) — der Saldo und der Kontoauszug mit laufendem Saldo,
  so wie die Kundenkonten sie führen; die Kundenansicht zeigt dasselbe Konto
  für jede Lieferstelle.

Die Versorgungsbänder sind so breit wie die Zeit, die jeder Zustand galt; der
Lokationsbündelcode trägt seinen BDEW-Wortlaut; das Feld Messwerte zeigt dazu
die Qualitätsnote des Dienstes und jede Korrektur mit ihrem Grund; und von
einer Messlokation aus geöffnet (`?knoten=`), markiert die Seite diesen Knoten
im Messkonzept. Im Verlauf sagt jede Nachricht, wer sie ausgelöst hat —
automatisch, freigegeben mit unverändertem oder geändertem Vorschlag (in der
Farbe des Assistenten) oder eine Person.

Jedes Feld antwortet oder lehnt für sich ab; ein Dienst, der nicht antwortet,
leert die Seite nie.

[![Die Lokation-Seite: Versorgungsbänder, das aus dem Lokationsbündel gezeichnete Messkonzept, das Messwerteband und der Lastgang](lokation-light.png)](lokation-light.png)
[![Die Lokation-Seite: Versorgungsbänder, das aus dem Lokationsbündel gezeichnete Messkonzept, das Messwerteband und der Lastgang](lokation-dark.png)](lokation-dark.png)

## Nachrechnen

Eine Rechnung in Prüfung öffnet **Nachrechnen**: Die Abrechnung rechnet sie
aus dem nach, woraus sie ausgestellt wurde. Das Ergebnis steht vorn —
„Stimmt überein" mit dem Betrag oder „Weicht ab" mit der Position, die sich
nicht nachrechnen lässt, und ob das Siegel der ausgestellten Rechnung noch
gilt —, dann jede Position mit der Menge und dem Preis, aus denen sie kommt,
der Regel dahinter und der Rechnung. Nichts davon rechnet der Desk.

[![Nachrechnen: zuerst das Ergebnis, dann jede Position mit ihren Quellen](nachrechnen-light.png)](nachrechnen-light.png)
[![Nachrechnen: zuerst das Ergebnis, dann jede Position mit ihren Quellen](nachrechnen-dark.png)](nachrechnen-dark.png)

In der Rolle Lieferant zeigt dir **Rechnungsstellung** den erfassten Ausstellungszeitpunkt. Unter **Bereitstellung beim Kunden** findest du die Zustellnachweise zur ausgewählten Rechnung. Veröffentlichung und Öffnung im Kundenportal sowie eine bestätigte Zustellung haben eigene Zeitpunkte. Bei einer Übergabe an den Versanddienst, einem unterdrückten Versand oder einer fehlgeschlagenen Zustellung bleibt die Bereitstellung offen, solange kein anderer Kanal sie bestätigt.

## Gegenparteien

Öffne bei einer Vorabinformation zum iMS-Ersteinbau (21029) die Prozessdetails. Bei einer empfangenen Vorabinformation kannst du für deine Entscheidung die Messlokation, die MP-ID des ankündigenden gMSB, deine adressierte MP-ID, die BGM-Dokumentennummer und die CNI-Vorgangsnummer direkt aus den Details kopieren. Unter **Geschäftsantwort** siehst du, ob dein wMSB für die Antwort zuständig ist, dein gMSB auf die Antwort wartet, LF oder NB eine Information erhalten hat oder die Empfängerrolle ungeklärt ist. Die Gegenpartei-Akte bewertet die Fristeinhaltung erst mit belegter Eingangszeit beim wMSB. Für den empfangenden wMSB läuft die Frist ab dem erfassten Eingang (BK6-24-174, WiM Strom Teil 1 Kap. 3.5.2 Nr. 1–4, S. 61–64).

**Gegenparteien** listet jeden Marktpartner, den die Prozessüberwachung
gezählt hat, und jeder öffnet seine Akte — auch von der Gegenpartei auf einer
Prozessseite aus: wie seine Antworten gegen ihre Fristen eingingen, der Anteil
fristgerechter Antworten nur, wo die Prozessüberwachung einen nennt (unter
ihrer Schwelle nur die Anzahlen), seine Ablehnungen mit dem Wortlaut der
Liste, die den Code definiert, und jeder Prozess hinter einer Zahl. Die
Begriffe stehen unter „Begriffe"; „Als Nachweis exportieren" lädt die Akte als
CSV herunter.

[![Die Akte einer Gegenpartei: Kennzahlen, Ablehnungen mit Wortlaut, die Prozesse, Export als Nachweis](gegenpartei-light.png)](gegenpartei-light.png)
[![Die Akte einer Gegenpartei: Kennzahlen, Ablehnungen mit Wortlaut, die Prozesse, Export als Nachweis](gegenpartei-dark.png)](gegenpartei-dark.png)

## Klärfälle, Sperraufträge, Feldaufträge, Zahlungen, Anlagen

Öffne bei einem freigegebenen Lieferbeginn Strom den ursprünglichen Klärfall. Unter **Zustellung im Lieferbeginn** siehst du getrennt, ob für die Bestätigung an den neuen Lieferanten und die Meldung an den bisherigen Lieferanten noch ein Nachweis aussteht, ein signierter AS4-Empfangsbeleg vorliegt oder die Nachricht lokal zugestellt wurde. Den vorgesehenen Empfänger siehst du schon, während du wartest. Unter **Nachweisdetails** findest du die Nachrichten-ID und die Kennungen des Nachweises. Nach Abschluss suchst du den Prozess über seinen Geschäftsschlüssel. Falls es bereits eine neue Anmeldung für dieselbe MaLo gibt, suchst du nach der ursprünglichen Prozess-ID. Mit **Ursprünglichen Klärfall öffnen** kommst du zurück zu den Nachweisen.

Mit **Falllink kopieren** teilst du den Klärfall. Wer den Link öffnet, sieht den aktuellen Stand mit den eigenen Berechtigungen.

Öffne den **Klärfall** in Heute. Oben siehst du die Ursache mit ihrer
Codeliste und die zuständige Rolle. Fehlt der Termin, steht dort „Frist
unbekannt“. Die Prozessüberwachung schlägt den nächsten Schritt vor. Bietet
sie eine Korrektur an, wähle „Korrigieren & senden“. Für eine andere erlaubte
Antwort gib eine Begründung ein. Den technischen Hinweis und die
Befehlskennungen findest du unter „Aktionsdetails“. Im Verlauf steht der
jeweilige Befehl unter „Befehlsdetails“. Bei einem Fall ohne Korrektur
kannst du ihn übernehmen oder mit Begründung abschließen.

Mit „Rückgängig“ innerhalb von fünf Sekunden nimmst du die Entscheidung vor
dem Versand zurück. Der Fokus kehrt zur Aktion zurück. Bei einer Ablehnung
bleibt deine Begründung erhalten und der Fokus springt zu „Details“. Meldet
die Prozessüberwachung einen abgeschlossenen Fall, aktualisiert der Desk den
Fallstatus und bietet keine weitere Entscheidung an. Geht die
Antwort verloren, bleibt das Ergebnis unbekannt. Beim nächsten Laden liest
der Desk den Fall erneut und verlinkt seinen aktuellen Status und Verlauf.
Dabei sendet er keine Entscheidung. Auch eine andere Person kann den
Fallstatus geändert haben.

**Sperraufträge** listet für den Netzbetreiber jeden offenen Sperr- und
Entsperrauftrag, die früheste Frist zuerst. Mit den Schaltflächen über der
Liste siehst du nur einen Schritt: **Stornierung**, **Antwort**, **Vor Ort**
oder **Rückmeldung**.

- **Auftrag beantworten.** Wähl **Bestätigen** oder **Ablehnen** und danach den
  Antwortcode an seinem Wortlaut. Kam der Auftrag zu spät, ist die passende
  Ablehnung schon gewählt und als Vorschlag markiert; du kannst eine andere
  wählen. Manche Codes verlangen eine Begründung oder die Kosten.
- **Stornierung beantworten.** Sie steht vor allem anderen am Auftrag.
- **Besuch melden.** Sag, ob er ausgeführt wurde, nicht ausgeführt wurde oder
  der Messstellenbetreiber abgelehnt hat. Vor dem Senden sagt dir der Desk, ob
  der Auftrag damit endet oder für einen weiteren Besuch offen bleibt.

Jeden Schritt kannst du wie eine Freigabe zurücknehmen, solange er vorgemerkt
ist. Geht die Antwort verloren, liest der Desk den Auftrag neu, bevor du noch
einmal entscheidest. Ein Besuch zählt nicht doppelt.

[![Ein Sperrauftrag, der zu spät kam, mit der vorgeschlagenen Ablehnung](sperrauftraege-light.png)](sperrauftraege-light.png)
[![Ein Sperrauftrag, der zu spät kam, mit der vorgeschlagenen Ablehnung](sperrauftraege-dark.png)](sperrauftraege-dark.png)

**Feldaufträge** listet für den Netzbetreiber und den Messstellenbetreiber die
Arbeit, für die jemand vor Ort sein muss: einen Zählerwechsel, ein iMSys, eine
Inbetriebsetzung oder eine Änderung der Technik, die ein Marktpartner bestellt
hat. Mit den Schaltflächen über der Liste siehst du nur einen Schritt:
**Planen**, **Vor Ort**, **Melden** oder **Klären**.

- **Termin planen.** Trag den Tag und die Uhrzeiten ein und die Auftragsnummer
  deines Dienstleisters. Der Desk nennt den letzten Arbeitstag im vereinbarten
  Zeitraum.
- **Ergebnis melden.** Sag, ob die Arbeit getan ist, und füll aus, was diese
  Arbeit verlangt, etwa beide Zähler mit ihren Zählerständen. Fährt noch jemand
  hin, verschieb den Termin: Mit der Meldung ist der Auftrag beendet.
- **Stornieren.** Sag, warum. Ein Auftrag eines Marktpartners endet nur mit
  seinem Ergebnis.

Eine abgewiesene Meldung steht oben, bis sie geklärt ist. Ein angebundenes
Werkzeug füllt dieselben Aufträge aus, du siehst seine Termine und Ergebnisse
also hier.

[![Ein Zählerwechsel, dessen Ergebnis fällig ist, mit beiden Zählern zum Ausfüllen](feldauftraege-light.png)](feldauftraege-light.png)
[![Ein Zählerwechsel, dessen Ergebnis fällig ist, mit beiden Zählern zum Ausfüllen](feldauftraege-dark.png)](feldauftraege-dark.png)

**Zahlungen** listet für den Lieferanten jede Zahlung, die kein Konto
genommen hat — jede mit dem Konto, das die Kundenkonten vorschlagen, und einer
Taste, <kbd>A</kbd>, um sie zuzuordnen — und jedes überfällige Guthaben mit
„Ausgezahlt". Beides sind Zeilen des Arbeitsvorrats. Eine IBAN erscheint nur
so, wie der Dienst sie maskiert.

Eine **Anlage**-Seite — geöffnet über die „Erzeugung" einer Marktlokation
oder eine Zeile im Arbeitsvorrat von Netz (kein MaStR-Eintrag, Förderende
naht, im Vormonat nicht abgerechnet) — zeigt die Angaben der EEG-Abrechnung
mit dem Förderende groß und die zwölf zuletzt abgerechneten Monate,
ausgezahlt, wo die Kundenkonten es sagen; ein Monat öffnet seine Abrechnung
mit der Rechtsgrundlage jeder Position.

## Der Lieferant beginnt beim Kunden

**Kunden** findet einen Kunden: Tippe den Anfang eines beliebigen Worts eines
Namens, eine Kundennummer oder die MaLo-ID einer Lieferstelle, und die
Kundenverwaltung antwortet schon beim Tippen aus einem Index — höchstens 20
Kunden; im Browser wird nichts durchsucht.

[![Kunden: drei Kunden, die zu „Muster" passen](kunden-light.png)](kunden-light.png)
[![Kunden: drei Kunden, die zu „Muster" passen](kunden-dark.png)](kunden-dark.png)

Ein Kunde zeigt seine Lieferstellen, die neueste zuerst, mit dem Stand ihrer
Belieferung — Anmeldung läuft, beliefert seit, beendet zum — und, wo ein
Prozess läuft, der Frist-Uhr seiner frühesten Frist, alles aus einem
Lesevorgang. Ein Kunde mit mehr als 200 zeigt die neuesten 200 und die
Gesamtzahl; ⌘K findet jede andere über ihre MaLo-ID. Jede öffnet die Prozesse
ihrer MaLo. Zahlungsdaten gehören nicht zur Ansicht.

[![Ein Kunde mit drei Lieferstellen in unterschiedlichem Stand](kunde-light.png)](kunde-light.png)
[![Ein Kunde mit drei Lieferstellen in unterschiedlichem Stand](kunde-dark.png)](kunde-dark.png)

Auch <kbd>⌘K</kbd> findet Kunden:

[![Die Befehlspalette listet Kunden für „Muster"](palette-kunden-light.png)](palette-kunden-light.png)
[![Die Befehlspalette listet Kunden für „Muster"](palette-kunden-dark.png)](palette-kunden-dark.png)

Eine Frage, die du in die Palette tippst, geht an den Assistenten auf der
Seite, auf der du bist — unter einem Prozess, einem Kunden oder einer
Freigabe — und wird dort beantwortet.

[![Die Befehlspalette übergibt eine Frage an den Assistenten](palette-fragen-light.png)](palette-fragen-light.png)
[![Die Befehlspalette übergibt eine Frage an den Assistenten](palette-fragen-dark.png)](palette-fragen-dark.png)

## Zustellungen: wer die Ereignisse bekommt

**Zustellungen** ist die Webhook-Oberfläche jedes Dienstes, der eine hat —
Prozessüberwachung, Marktstammdaten, Kundenverwaltung, Messwerte,
Rechnungseingang, Abrechnung, Netzentgelte und Produktkatalog —, gelesen und geschrieben über
die Abonnement-API des Dienstes selbst (siehe
[Webhook subscriptions](@/docs/architecture/erp-integration.md#webhook-subscriptions));
der Desk speichert davon nichts. Du wählst den Dienst; seine Endpunkte stehen
mit URL und der Angabe, ob sie aktiv sind, in der Liste. Ein Endpunkt aus
`[[subscriptions.endpoints]]` des Dienstes trägt **aus der Konfiguration, nur
lesen**: Er ändert sich in der TOML, nicht hier.

Öffnest du einen Endpunkt, siehst du seine Zustellungen — jede mit Ereignistyp,
dem Status des Dienstes und dem letzten HTTP-Statuscode, der Laufzeit und
**Erneut senden**. Öffne den Ereignistyp, um vor dem erneuten Senden die
Quelle und die Ereignis-ID zu prüfen. **Testereignis senden** zeigt die Antwort sofort, **Letzten
Tag erneut senden** plant alles seit gestern Mitternacht (Europe/Berlin) erneut
ein, und **Schlüssel erneuern** gibt einen neuen Signaturschlüssel aus, während
der bisherige noch 24 Stunden mitsigniert. Einen neuen Endpunkt legst du unter
der Liste an; seinen Signaturschlüssel siehst du genau einmal, mit einem Knopf
zum Kopieren — der Dienst gibt ihn nie wieder heraus. Ob du das alles darfst,
entscheidet der Dienst über Cedar (`manage-subscription`); eine Ablehnung kommt
mit ihrem Grund.

[![Zustellungen: ein konfigurierter Endpunkt nur lesbar und die Zustellungen des Portals mit Statuscode, Laufzeit und erneutem Senden](zustellungen-light.png)](zustellungen-light.png)
[![Zustellungen: ein konfigurierter Endpunkt nur lesbar und die Zustellungen des Portals mit Statuscode, Laufzeit und erneutem Senden](zustellungen-dark.png)](zustellungen-dark.png)

## Einrichtung: bereit für den Produktivstart

**Einrichtung** öffnet mit der Checkliste des Deployments, so wie die
Marktkommunikation sie aus jedem unter `[[einrichtung.dienst]]` genannten Dienst
zusammenführt (siehe [Einrichtung](@/docs/guide/einrichtung.de.md)): ein Punkt
pro Bereich — Identitäten, Zertifikate, Bilanzierung, Zugriff, Erreichbarkeit,
Formatabdeckung, Konfiguration —, jeder mit seiner Ampel als Symbol und Wort,
und darunter jeder Befund in den Worten des meldenden Dienstes, mit dem Pfad
der Einstellung, einem Link auf ihren Eintrag im Handbuch, wo sie eine
Betreibereinstellung ist, und dem Quellen-Chip der Regel. Ein Dienst, der nicht
gefragt werden kann, ist **nicht erreichbar** — unbekannt, nicht fehlerhaft;
antwortet einer mit etwas anderem als einem Bericht, wird die Antwort so
gezeigt, wie sie kam. Die Liste fragt alle 15 Sekunden und auf **Jetzt prüfen**
erneut; jede Farbe und das Ergebnis oben stammen vom Dienst.

[![Einrichtung: die Checkliste des Deployments mit einer blockierten Identität, einem unerreichbaren Dienst und einer unlesbaren Antwort](einrichtung-light.png)](einrichtung-light.png)
[![Einrichtung: die Checkliste des Deployments mit einer blockierten Identität, einem unerreichbaren Dienst und einer unlesbaren Antwort](einrichtung-dark.png)](einrichtung-dark.png)

## Die Konfiguration vorschlagen lassen

Unter der Checkliste fragt **Vorschlag**, was die Konfiguration braucht, und
sonst nichts: den Tenant, die Rollen, die das Deployment spielt, und die MP-ID
jeder Rolle,
die primäre MP-ID, wo es mehrere gibt, die Bilanzkreise eines Lieferanten je
Sparte, die verbundenen Lieferanten, das AS4-Schlüsselmaterial als Dateipfade
und wo die anderen Dienste laufen. Er beginnt bei dem, womit das Deployment
schon läuft. Daneben schlägt die Marktkommunikation eine Datei pro Dienst vor —
`makod.toml`, `processd.toml` —, jede Zeile gegen das Geladene als **neu**,
**unverändert** oder **entfällt** markiert, unter der Regel oder dem Dokument,
das sie erfüllt; eine Angabe, die niemand gemacht hat, ist eine **Lücke**
(`# FEHLT:`), deren **Zur Frage** zu der Frage springt, die sie füllt, und eine
Antwort, die eine Regel bricht — eine Gas-Rolle unter einem `99…`-Code,
Schlüsselmaterial statt eines Pfads —, wird mit ihrer Quelle abgelehnt.
**Kopieren** und **Herunterladen** geben die Datei heraus; auf einen Server wird
nichts geschrieben.

**Aus einem Satz** liest einen Satz — „Wir sind Lieferant Strom und Gas, Strom
unter 9900357000004" — in vorgeschlagene Antworten, jede mit **Übernehmen**
oder **Verwerfen** angeboten; eine MP-ID, die nicht im Satz steht, wird nie
angeboten. Ohne den Assistenten funktioniert die Befragung genauso. Ein Befund
in der Checkliste, dessen Behebung eine Antwort ist, bietet **Im Vorschlag
beheben** an.

[![Vorschlag: ein Satz, der die Befragung vorbelegt, und die vorgeschlagene makod.toml Zeile für Zeile](einrichtung-vorschlag-light.png)](einrichtung-vorschlag-light.png)
[![Vorschlag: ein Satz, der die Befragung vorbelegt, und die vorgeschlagene makod.toml Zeile für Zeile](einrichtung-vorschlag-dark.png)](einrichtung-vorschlag-dark.png)

## Eine Nachricht vor dem Produktivstart proben

Unter dem Vorschlag liegt der Probelauf: Wähle eine der Nachrichten, die ein
Lieferant als Erstes sendet — Anmeldung, Abmeldung oder Kündigung, Strom
(55001, 55004, 55016) oder Gas (44001, 44004, 44016) —, prüfe die Angaben, die
mit den Beispielwerten der Profile beginnen, und starte mit <kbd>⌘↵</kbd>. Die
Marktkommunikation baut die Nachricht durch dieselbe Tür, die eine echte nimmt,
hält sie gegen ihr Profil und die Prüfung vor dem Senden und **sendet und
speichert nichts**.

Die Antwort ist ihre eigene: **Besteht**, oder **Abgelehnt** mit der Ablehnung,
die der echte Befehl bekäme — bevor es eine Nachricht gab, oder durch die
Prüfung der gebauten. Darunter die Nachricht selbst, Segment für Segment:
Position, Tag und MIG-Nummer, der AHB-Name der Stelle unter dem Profil der
eigenen Formatversion der Nachricht (über dem Raster genannt) und der Inhalt,
wobei das Datenelement, das ein Befund nennt, an seiner Stelle markiert ist und
der Befund darunter steht. Eine Liste der Befunde setzt den Fokus auf jedes
Segment; die Pfeiltasten bewegen sich durch das Raster; der Interchange, wie er
gesendet würde, lässt sich kopieren. Einen Befehl, den das Deployment nicht
proben kann, oder eine Marktrolle, die es nicht erklärt, lehnt der Dienst in
seinen Worten ab.

[![Ein Probelauf einer 44004 Abmeldung, abgelehnt von der Prüfung vor dem Senden, das fehlerhafte Datenelement markiert](probelauf-light.png)](probelauf-light.png)
[![Ein Probelauf einer 44004 Abmeldung, abgelehnt von der Prüfung vor dem Senden, das fehlerhafte Datenelement markiert](probelauf-dark.png)](probelauf-dark.png)

## In Telefonbreite

Unter 768 px klappt die Seitenleiste weg: Der Button am Anfang der oberen Leiste
öffnet sie als Sheet über der Ansicht, und esc, ein Tippen daneben oder eine
Auswahl schließt sie, mit dem Fokus zurück auf dem Button. Die Seitenleiste
gruppiert die Ansichten unter **Arbeit**, **Nachschlagen** und **System**. Die
Suche schrumpft auf ihr Symbol, eine Listen-Detail-Ansicht zeigt immer nur
einen Bereich, und keine Ansicht scrollt seitwärts.

[![Einrichtung in Telefonbreite](telefon-einrichtung-light.png)](telefon-einrichtung-light.png)
[![Die Ansichten als Sheet in Telefonbreite](telefon-ansichten-dark.png)](telefon-ansichten-dark.png)

## Eine Rolle zur Zeit

Wer mehrere Marktrollen innehat, trägt immer eine zur Zeit — **Netz** (NB),
**Lieferant** (LF), **Messstelle** (MSB), **Energieservice** (ESA) —, gewählt in
der Werkzeugleiste oder mit <kbd>⌃1</kbd>–<kbd>⌃4</kbd>. Das Abzeichen nennt
die Rolle, die du trägst, und jede Rolle hat ihre eigene Startseite; beim Wechsel bleiben keine Daten der verlassenen
Rolle sichtbar. Angeboten werden die Rollen, die deine Anmeldung nennt; was eine
Rolle lesen darf, ist die Cedar-Policy des jeweiligen Dienstes.

[![Der Rollenwechsel in der Werkzeugleiste](rolle-light.png)](rolle-light.png)
[![Der Rollenwechsel in der Werkzeugleiste](rolle-dark.png)](rolle-dark.png)

## Du und deine Tasten

Dein Name steht unten in der Seitenleiste. Sein Menü zeigt die Marktrollen, die
du innehast, und stellt das Erscheinungsbild ein — System, Hell oder Dunkel —
und die **Sprache**, Deutsch oder English; beides wird in diesem Browser
gespeichert. Auf Englisch bleibt das Vokabular des Markts deutsch — MaLo, Frist,
Antwortfrist, PID, APERAK, die Namen der Fundstellen, Marktpartner-ID, die
Prozessnamen —, weil es das Wort ist, das die Festlegungen und die Gegenseite
verwenden. Datum und Zahlen folgen dem Stil der Sprache (`02/11/2026, 11:00`
auf Englisch), und jeder Zeitpunkt ist weiterhin Berliner Zeit. Jede Ansicht,
⌘K, die Tastaturübersicht, die Namen der Rollen und Dienste und die Frage, die
der Desk dem Assistenten stellt, sprechen die gewählte Sprache; was ein Dienst
schreibt — ein Befund, eine Ablehnung, ein Grund —, erscheint in seinen eigenen
Worten. <kbd>⌘/</kbd> listet von überall jede Taste, auf die der Desk reagiert.

[![Das Kontomenü](konto-light.png)](konto-light.png)
[![Das Kontomenü](konto-dark.png)](konto-dark.png)
[![Die Tastaturkürzel](tastatur-light.png)](tastatur-light.png)
[![Die Tastaturkürzel](tastatur-dark.png)](tastatur-dark.png)

## Was der Desk nicht tut

- **Eine Frist, einen Werktag, einen Betrag oder ein Ergebnis berechnen** —
  alles davon auf dem Bildschirm stammt vom Dienst.
- **Einen Betrag runden oder ein Datum verschieben** — beides bleibt genau so,
  wie der Dienst es gesendet hat, in Berliner Zeit.
- **Daten zeigen, die er nicht typisieren kann** — eine Ansicht liest nur Tools,
  deren Antwort eine deklarierte Form hat.
- **Entscheiden, wer handeln darf** — er bietet jede Aktion an, und die Policy
  des Dienstes antwortet.

## Geänderte Dienste und wiederholte Anfragen

Weicht die Schnittstelle eines Dienstes vom Schema des Desk ab, nennt ein
Banner den Dienst. In der Prozess-, Freigabe- und Klärfallansicht kannst du
die betroffene Prozessentscheidung dann nicht auslösen. Sobald das Fenster
wieder den Fokus bekommt, prüft der Desk die Schnittstellen erneut.

Eine Entscheidung verlässt den Desk mit einem `Idempotency-Key`, sodass eine
unterwegs wiederholte Anfrage beim Dienst eine Entscheidung bleibt. Eine, die
beim Schließen des Tabs gesendet wurde — ihr Halten bei `pagehide`
abgeschlossen —, bekommt ihre Antwort vielleicht nie zu sehen; der nächste
Aufruf zeigt sie unter „Beim letzten Mal gesendet" mit dem, was der Dienst
daraus gemacht hat, bis du den Hinweis bestätigst. Bei einer Freigabe siehst
du den hinterlegten Ausgang. Bei einem LF-Klärfall zeigt dir der Desk in der
ursprünglichen Rolle den aktuellen Fallstatus. Bei Rechnungsdisput,
Prüfposten, geparkter Buchung und gehaltener Rechnung steht dort, dass das
Ergebnis der Anfrage unbekannt ist. Prüfe den Eintrag in der jeweiligen
Liste. Beim Öffnen und Bestätigen des Hinweises sendest du keine Entscheidung.

Hat der Assistent für die Freigabe auf einer Prozessseite einen Vorschlag
vorbereitet, zeigt ihn die Entscheidungsleiste — gekennzeichnet, mit dem
Urteil der Prüfung (agentds Prüfvermerk): Nur ein Vorschlag, der
Entscheidungsbaum und Vorabprüfung bestanden hat, lässt sich übernehmen
(„Übernehmen"); ein abgelehnter oder ungeprüfter sagt, warum, und die eine
Aktion der Leiste ist „Bearbeiten", die die Entscheidung leer öffnet. Die
Entscheidung selbst wartet nie auf den Assistenten.

## Für Entwickler

`/dev/gallery` (Entwicklungs-Builds) zeigt jedes Farb-Token, die Schriftskala,
jeden Status und jedes Bedienelement in jedem Zustand, hell und dunkel
nebeneinander — die Seite, auf der eine Designänderung geprüft wird. Die
Screenshots auf dieser Seite stammen aus dem Produktions-Build.

[![Die Galerie des Designsystems, hell und dunkel nebeneinander](gallery.png)](gallery.png)

| Befehl | Was er tut |
|---|---|
| `just dev` | jeder Dienst, der Seed und der Desk mit Hot Reload |
| `just dev-ui` | der Desk allein auf seinen aufgezeichneten Antworten (`desk/fixtures`) |
| `just desk-gen` | `services/*/mcp.snapshot.json` aktualisieren und die Typen des Desks neu erzeugen |
| `just desk-check` | erzeugte Typen aktuell, `tsc`, Biome, Vitest, der Produktions-Build in seinem Größenbudget — Teil von `just ci` |
| `just desk-screenshots` | die Screenshots auf dieser Seite neu erzeugen |
| `just desk-budgets` | die Interaktionsbudgets im Browser messen (unten); nicht Teil von `just ci` |
| `just desk-journeys` | Prüft Rollenwechsel und Navigation, Freigaben, mobile Detailansichten, Kundensuche und Seitenwechsel in Chromium. |
| `just desk-axe` | axe-core über Spur, Beleg, Pille und Aktionsbereich von ⌘K des Assistenten und die Prozessseite; nicht Teil von `just ci` |
| `just desk-aria` | den Barrierefreiheitsbaum jeder Route gegen seine Basis in `desk/aria/` (`--bless` nach einer gewollten Änderung); nicht Teil von `just ci` |

`cargo xtask check-desk` hält die ersten beiden Regeln, die
`mcp.snapshot.json` jedes Dienstes die dritte. Die Screenshots erzeugt
`desk/scripts/screenshots.ts`: Vite liefert den Desk aus, die Antworten jedes
Dienstes sind aufgezeichnete Antworten im Schema, das er deklariert, der Stream
von agentd ist ein aufgezeichneter Lauf, die Browseruhr ist fest und die Zone
ist Europe/Berlin, sodass jeder Lauf dieselben Bilder zeichnet.

Zwei Lint-Regeln stehen neben `check-desk`: Biomes Plugin
`desk/lint/zahlen.grit` lehnt `Number(` und `parseFloat(` außerhalb von
`src/format/` schon beim Tippen ab — ein Betrag ist ein `Decimal`-String, und
eine Gleitkommazahl würde einen Cent verlieren oder erfinden —, und
`desk/scripts/umfang.ts` lässt `desk-check` scheitern, wenn das Einstiegsskript
oder das Stylesheet sein gzip-Budget überschreitet. Das Drift-Banner fragt jeden
Dienst, den die Ansicht liest, mit einem `HEAD` nach seinem Dokument und
vergleicht die beiden Fingerabdrücke, die er nennt — den des Dokuments (`ETag`)
und den seiner typisierten Werkzeuge (`mako-mcp-surface`) —, mit denen, die
`npm run gen` in `src/data` geschrieben hat.

Der Desk wird zum Client der dokumentierten REST-API: `npm run gen` führt
außerdem jede eingecheckte `services/<dienst>/openapi.json` so zu
`desk/openapi.json` zusammen, wie das Gateway sie weiterleitet, und schreibt
die Typen, die `openapi-fetch` liest (`src/data/api/`); ein Pfad, den kein
Dokument beschreibt, besteht die Typprüfung nicht, und `desk-check` lehnt
veraltete Typen ab. Ansichten wechseln Dienst für Dienst, sobald dessen
Dokument da ist. Das Gateway (`desk/deploy/gateway.yaml`) leitet je Dienst nur
`/mcp`, sein Dokument und die Schreibrouten weiter, die der Desk aufruft — nie
`/admin`, `/metrics` oder `/health`. Biomes Plugin `desk/lint/html.grit` lehnt
rohe HTML-Senken und ein aus einem Wert gebautes `href` ab, sodass der Text
einer Gegenpartei immer als Text erscheint.

Der Stream des Assistenten wird ohne agentd und ohne Modell getestet:
`desk/fixtures/run-*.jsonl` sind aufgezeichnete Läufe, ein Stream-Ereignis pro
Zeile, so wie agentd es sendet (beantwortet, gestoppt, ein Lesevorgang mit
verborgener Quelle, ein verspätet gesendeter erster Schritt, eine Antwort, die
lange genug zurückgehalten wird, um die Spur zu fotografieren), in Vitest von
`desk/src/test-support/aufzeichnung.ts` in den Desk eingespielt und für einen
Browserlauf von `desk/scripts/aufzeichnung.ts` als echter Event-Stream
ausgeliefert.

`just desk-budgets` misst drei Budgets in Chromium gegen den Produktions-Build,
mit dem Stream von agentd aus den aufgezeichneten Läufen, jedes am
95. Perzentil von 20 Läufen:

| Interaktion | Budget |
|---|---|
| erster gestreamter Schritt, nachdem die Frage gesendet wurde | ≤ 1 s |
| die ⌘K-Aktionen eines Eintrags, nachdem er gewählt wurde | ≤ 100 ms |
| eine per Tastatur getroffene Entscheidung, in ihrer Ansicht und in ⌘K | ≤ 100 ms INP |

Bevor es misst, beweist es, dass es scheitern kann: `run-verspaetet.jsonl`
sendet seinen ersten Schritt 1,5 s zu spät, und das erste Budget muss ihn
namentlich ablehnen. `just desk-axe` erreicht Spur, Beleg, Pille und
Aktionsbereich allein per Tastatur, hell und dunkel mit reduzierter Bewegung,
und scheitert an einem ernsten oder kritischen axe-Befund, einer laufenden
Animation, einem Bedienelement, das Tab nicht erreicht, oder einer
Quellenangabe, die beim Fokussieren von unten unter der oberen Leiste bleibt.
Der Desk-CI-Job führt beide und `just desk-aria` nach `just desk-check` aus.

`desk/AGENTS.md` enthält die Regeln für die Arbeit am Desk.
