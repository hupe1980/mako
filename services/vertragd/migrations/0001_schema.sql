-- ── vertragd schema — Contract & Customer Management (LF role) ───────────────
--
-- Data model:
--   Kunde (B2C: Haushalt/Gewerbe-SLP, B2B: Unternehmen/RLM)
--   ├── N × KundenIdentitaet  (OIDC portal users; 1:1 for B2C, 1:N for B2B)
--   ├── [B2B] Rahmenvertrag   (master framework contract)
--   │   └── N × Versorgungsvertrag (individual supply contract per site)
--   │         └── N × Vertragskomponente (per commodity: STROM|GAS|HEMS|...)
--   └── [B2C] Versorgungsvertrag (single contract, no Rahmenvertrag)
--         └── N × Vertragskomponente
--
-- Regulatory anchors, verified against the primary sources:
--   § 41 Abs. 5 EnWG      Preisänderungsanzeige (2 Wochen; Haushaltskunden 1 Monat)
--                         + fristloses Sonderkündigungsrecht (Satz 4)
--   § 41 Abs. 8 EnWG      Kündigungsbestätigung in Textform beim Lieferantenwechsel
--   § 41b Abs. 1/5 EnWG   Textform; Umzugssonderkündigung mit 6 Wochen
--   § 20 StromGVV/GasGVV  Kündigung der Grundversorgung: 2 Wochen, Textform
--   § 5 Abs. 2/3 GVV      Grundversorgungspreise: 6 Wochen, nur zum Monatsersten
--   § 38 Abs. 4 EnWG      Ersatzversorgung endet spätestens nach 3 Monaten
--   § 309 Nr. 9 BGB       Verbraucher: ≤ 24 Monate, Verlängerung nur unbefristet
--   DSGVO Art. 15/17/20   Auskunft, Löschung, Datenübertragbarkeit
--
-- The deadline arithmetic itself lives in `src/domain.rs`, not in SQL.

-- ── heute() — the business date ───────────────────────────────────────────────
--
-- Every date this schema compares against is a German calendar date — the day a
-- Frist runs out, a validity window opens, an obligation falls due.
-- PostgreSQL's own `current_date` answers the *session* time zone's date, which
-- on a UTC server is still yesterday between 23:00 and midnight Berlin time
-- (22:00 in summer). `heute()` states the conversion once, so it holds however
-- the connection was opened. The Rust side reads the same date through
-- `mako_fristen::heute`.
CREATE OR REPLACE FUNCTION heute() RETURNS date
    LANGUAGE sql STABLE
    AS $$ SELECT (now() AT TIME ZONE 'Europe/Berlin')::date $$;

CREATE EXTENSION IF NOT EXISTS btree_gist;
CREATE EXTENSION IF NOT EXISTS pg_trgm;

-- ── Kunden ────────────────────────────────────────────────────────────────────

CREATE TABLE kunden (
    erased_at TIMESTAMPTZ,
    id                  UUID        PRIMARY KEY DEFAULT gen_random_uuid(),
    tenant              TEXT        NOT NULL,
    kunden_nr           TEXT,
    kundentyp           TEXT        NOT NULL CHECK (kundentyp IN (
                            'B2C',          -- private household / SLP
                            'B2B_SLP',      -- small business / SLP
                            'B2B_RLM',      -- commercial & industrial / RLM
                            'B2B_HV'        -- high-voltage / directly connected
                        )),
    -- § 3 Nr. 57 EnWG: a Haushaltskunde buys energy predominantly for household
    -- consumption *or* consumes no more than 10 000 kWh a year for commercial
    -- purposes. It is therefore NOT the same fact as `kundentyp` — a small
    -- business under the threshold is one — and it decides three deadlines
    -- (§ 41 Abs. 5 notice, § 41b Abs. 5 Umzugskündigung, § 309 Nr. 9 BGB caps),
    -- so it is stored explicitly rather than guessed from the segment label.
    haushaltskunde      BOOLEAN     NOT NULL DEFAULT true,
    -- BO4E Geschaeftspartner (marktrolle=Endkunde)
    geschaeftspartner   JSONB,
    -- BO4E Person (B2C natural persons only; NULL = legal entity)
    person              JSONB,
    -- BO4E Zahlungsinformation (IBAN/BIC for SEPA; validated mod-97 on PUT)
    zahlungsinformation JSONB,
    organisations_id    TEXT,           -- company/org identifier from ERP
    umsatzsteuer_id     TEXT,           -- VAT-ID for B2B XRechnung
    zahlungsziel_tage   INTEGER     NOT NULL DEFAULT 14,
    -- The claim requests a check of both parties’ dated evidence at billing.
    stromwiederverkaeufer BOOLEAN   NOT NULL DEFAULT false,
    electricity_reseller_evidence JSONB NOT NULL DEFAULT '[]'
        CHECK (jsonb_typeof(electricity_reseller_evidence) = 'array'),
    -- § 27 Abs. 38 Nr. 1/2 UStG admit an invoice to an Unternehmer in an
    -- electronic format that is not § 14 Abs. 1 Satz 6 UStG only „vorbehaltlich
    -- der Zustimmung des Empfängers"; § 14 Abs. 1 Satz 6 Nr. 2 UStG makes an
    -- agreed EDI format an E-Rechnung where its data extract into EN 16931.
    -- NULL = not recorded, which refuses the grace — never read as either answer.
    zustimmung_sonstige_erechnung BOOLEAN,
    edi_zustimmung      BOOLEAN,
    edi_extrahierbar    BOOLEAN,
    sepa_erlaubt        BOOLEAN     NOT NULL DEFAULT true,
    erp_customer_id        TEXT,           -- CRM idempotency key
    notizen             TEXT,
    created_at          TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at          TIMESTAMPTZ NOT NULL DEFAULT now(),
    -- What the customer search matches: every word of the name and the
    -- Kundennummer, lowercased, each preceded by a space, so „starts a word"
    -- is one pattern (`LIKE '% muster%'`) a trigram index answers at any
    -- tenant size — a search must not read every customer per keystroke.
    suchtext            TEXT GENERATED ALWAYS AS (lower(
                            ' ' || COALESCE(person->>'vorname', geschaeftspartner->>'vorname', '')
                         || ' ' || COALESCE(person->>'nachname', geschaeftspartner->>'nachname', '')
                         || ' ' || COALESCE(geschaeftspartner->>'name1', '')
                         || ' ' || COALESCE(kunden_nr, ''))) STORED,
    UNIQUE (tenant, id),
    UNIQUE (tenant, kunden_nr)
);

COMMENT ON TABLE kunden IS
    'Legal entity (B2C person or B2B company). Not the portal user. '
    'KundenIdentitaeten maps OIDC identities to a Kunde.';

COMMENT ON COLUMN kunden.haushaltskunde IS
    '§ 3 Nr. 57 EnWG Haushaltskunde. Drives the § 41 Abs. 5 notice period, the '
    '§ 41b Abs. 5 Umzugskündigung and the § 309 Nr. 9 BGB term caps.';

COMMENT ON COLUMN kunden.person IS
    'BO4E Person BO — B2C natural person (vorname, nachname, geburtsdatum, anrede). '
    'NULL = legal entity (B2B). Validated on PUT /kunden/{id}/person.';

COMMENT ON COLUMN kunden.zahlungsinformation IS
    'BO4E Zahlungsinformation COM (IBAN, BIC, Zahlungsart). '
    'IBAN validated via ISO 13616 mod-97 on PUT. NULL = no SEPA mandate.';

CREATE INDEX kunden_typ     ON kunden (tenant, kundentyp);
CREATE INDEX kunden_suche   ON kunden USING gin (suchtext gin_trgm_ops);
-- UNIQUE partial index for ON CONFLICT (tenant, erp_customer_id) DO UPDATE
CREATE UNIQUE INDEX kunden_erp_unique ON kunden (tenant, erp_customer_id)
    WHERE erp_customer_id IS NOT NULL;

-- ── KundenIdentitaeten (Portal Users) ────────────────────────────────────────

CREATE TABLE kunden_identitaeten (
    id              UUID        PRIMARY KEY DEFAULT gen_random_uuid(),
    customer_id     UUID        NOT NULL,
    tenant          TEXT        NOT NULL,
    oidc_sub        TEXT        NOT NULL,
    email           TEXT,
    display_name    TEXT,
    -- The identity's one restriction (B2B site scope): it sees only the MaLos
    -- whose contract's standort_bezeichnung matches. NULL sees every MaLo of the Kunde.
    standort_filter TEXT,
    aktiv           BOOLEAN     NOT NULL DEFAULT true,
    eingeladen_am   TIMESTAMPTZ,
    letzter_login   TIMESTAMPTZ,
    created_at      TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at      TIMESTAMPTZ NOT NULL DEFAULT now(),
    FOREIGN KEY (tenant, customer_id) REFERENCES kunden(tenant, id) ON DELETE CASCADE,
    CHECK (btrim(oidc_sub) <> ''),
    UNIQUE (tenant, oidc_sub)
);

COMMENT ON TABLE kunden_identitaeten IS
    'OIDC portal user identities mapped to a Kunde. '
    'B2C: 1:1. B2B: 1:N (one login per employee, optionally site-scoped). '
    'portald authorization: GET /kunden/authenticate?malo_id={malo_id}';

CREATE INDEX identitaeten_kunde ON kunden_identitaeten (customer_id, tenant) WHERE aktiv = true;
CREATE INDEX identitaeten_email ON kunden_identitaeten (tenant, email) WHERE email IS NOT NULL;

-- ── Rahmenverträge (B2B Framework Contracts) ─────────────────────────────────

CREATE SEQUENCE rahmenvertrag_nr_seq;

CREATE TABLE rahmenvertraege (
    id                      UUID        PRIMARY KEY DEFAULT gen_random_uuid(),
    customer_id               UUID        NOT NULL,
    tenant                  TEXT        NOT NULL,
    -- § 41 Abs. 1 Nr. 1 EnWG expects the contract to identify itself, and every
    -- invoice, Mahnung and support call quotes this number. Generated, so no
    -- contract can exist without one.
    rahmenvertrag_nr        TEXT        NOT NULL DEFAULT
                                'RV-' || to_char(heute(), 'YYYY') || '-' ||
                                lpad(nextval('rahmenvertrag_nr_seq')::TEXT, 8, '0'),
    status                  TEXT        NOT NULL DEFAULT 'AKTIV'
                            CHECK (status IN ('ENTWURF','AKTIV','GEKÜNDIGT','ABGELAUFEN')),
    gueltig_von             DATE        NOT NULL,
    gueltig_bis             DATE
                            CHECK (gueltig_bis IS NULL OR gueltig_von <= gueltig_bis),
    kuendigungsfrist_monate INTEGER     NOT NULL DEFAULT 3 CHECK (kuendigungsfrist_monate >= 0),
    auto_renewal            BOOLEAN     NOT NULL DEFAULT true,
    renewal_monate          INTEGER     NOT NULL DEFAULT 12 CHECK (renewal_monate >= 0),
    preisanpassungsformel   TEXT,
    portfolio_rabatt_prozent NUMERIC(5, 2),
    angebot_id              UUID,
    rechnungsstellung       TEXT        NOT NULL DEFAULT 'EINZEL'
                            CHECK (rechnungsstellung IN ('EINZEL', 'SAMMEL', 'POSITIONEN')),
    sammelrechnung_intervall TEXT        DEFAULT 'MONATLICH'
                            CHECK (sammelrechnung_intervall IN ('MONATLICH', 'QUARTALSWEISE', 'JAEHRLICH')),
    erp_rahmenvertrag_id    TEXT,
    notizen                 TEXT,
    created_at              TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at              TIMESTAMPTZ NOT NULL DEFAULT now(),
    UNIQUE (tenant, rahmenvertrag_nr),
    UNIQUE (tenant, customer_id, id),
    FOREIGN KEY (tenant, customer_id) REFERENCES kunden(tenant, id)
);

CREATE INDEX rahmen_kunden ON rahmenvertraege (customer_id, tenant, status);
CREATE UNIQUE INDEX rahmen_erp_unique ON rahmenvertraege (tenant, erp_rahmenvertrag_id)
    WHERE erp_rahmenvertrag_id IS NOT NULL;

-- ── GGV-Betreiber (§ 42b EnWG) ────────────────────────────────────────────────
--
-- The operator of a Gemeinschaftliche Gebäudeversorgung is the LF's *customer*
-- for the bundled GGV Sammelrechnung — the BG-7 buyer of that document. It is
-- deliberately not a Marktpartner: a GGV-Betreiber has no MP-ID and never
-- appears in MaKo (§ 42b keeps the participants' ordinary supply
-- relationships), so its master data lives here with every other buyer, not in
-- marktd. `ggv_id` is the operator-assigned community identifier billingd and
-- edmd key allocation and billing on; this table is the one place that says
-- who is behind it.

CREATE TABLE ggv_betreiber (
    tenant     TEXT        NOT NULL,
    ggv_id     TEXT        NOT NULL,
    customer_id  UUID        NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    PRIMARY KEY (tenant, ggv_id),
    FOREIGN KEY (tenant, customer_id) REFERENCES kunden(tenant, id)
);

COMMENT ON TABLE ggv_betreiber IS
    'The § 42b EnWG GGV operator as a Kunde — the BG-7 buyer of the bundled '
    'GGV Sammelrechnung. Keyed by the operator-assigned ggv_id billingd bills on.';

-- ── Online-Vertragsschluss: legal documents and the Bestellnachweis ──────────
--
-- § 312j Abs. 4 BGB: „Ein Vertrag nach Absatz 2 kommt nur zustande, wenn der
-- Unternehmer seine Pflicht aus Absatz 3 erfüllt." In the electronic retail
-- channel the record of the order is therefore the contract's existence, and
-- it is kept append-only: a row that could be edited proves nothing.

-- Refuses UPDATE and DELETE on an append-only evidence table.
CREATE OR REPLACE FUNCTION nur_anfuegen() RETURNS trigger
    LANGUAGE plpgsql AS $$
BEGIN
    RAISE EXCEPTION '% is append-only: % refused', TG_TABLE_NAME, TG_OP
        USING ERRCODE = 'restrict_violation';
END
$$;

-- The same refusal on a table the retention sweep reaches, with one door: a
-- DELETE inside the sweep's transaction (`mako.aufbewahrung_sweep = 'an'`) of
-- a row past its statutory floor. TG_ARGV[0] names the row's start column,
-- TG_ARGV[1] the floor in years; the period ends on the 31.12. of the year
-- that many years after the start year (§ 147 Abs. 3 Satz 1, Abs. 4 AO), so
-- the row is past it once heute() is in a later year. The sweep adds the
-- operator's extra years on top, so it never asks for a row this admits not.
CREATE OR REPLACE FUNCTION nur_anfuegen_bis_ablauf() RETURNS trigger
    LANGUAGE plpgsql AS $$
DECLARE
    beginn TIMESTAMPTZ;
BEGIN
    IF TG_OP = 'DELETE' AND current_setting('mako.aufbewahrung_sweep', true) = 'an' THEN
        beginn := (to_jsonb(OLD) ->> TG_ARGV[0])::timestamptz;
        IF extract(year FROM beginn AT TIME ZONE 'Europe/Berlin') + TG_ARGV[1]::int
               < extract(year FROM heute()) THEN
            RETURN OLD;
        END IF;
    END IF;
    RAISE EXCEPTION '% is append-only: % refused', TG_TABLE_NAME, TG_OP
        USING ERRCODE = 'restrict_violation';
END
$$;

-- The operator's legal documents as shown to the consumer — § 312i Abs. 1
-- Satz 1 Nr. 4 BGB: the Vertragsbestimmungen incl. AGB must be retrievable and
-- storable „bei Vertragsschluss". An order cites them by SHA-256, and every
-- hash it cites resolves here, so the words shown stay reproducible.
CREATE TABLE rechtsdokumente (
    id          UUID        PRIMARY KEY DEFAULT gen_random_uuid(),
    tenant      TEXT        NOT NULL,
    art         TEXT        NOT NULL CHECK (art IN (
                    'AGB','WIDERRUFSBELEHRUNG','MUSTER_WIDERRUFSFORMULAR','DATENSCHUTZ'
                )),
    version     INTEGER     NOT NULL CHECK (version > 0),
    inhalt      BYTEA       NOT NULL,
    media_type  TEXT        NOT NULL,
    sha256      TEXT        NOT NULL CHECK (sha256 = encode(sha256(inhalt), 'hex')),
    gueltig_ab  DATE        NOT NULL,
    created_at  TIMESTAMPTZ NOT NULL DEFAULT now(),
    UNIQUE (tenant, sha256),
    UNIQUE (tenant, art, version)
);

CREATE TRIGGER rechtsdokumente_nur_anfuegen
    BEFORE UPDATE OR DELETE ON rechtsdokumente
    FOR EACH ROW EXECUTE FUNCTION nur_anfuegen();

-- The Bestellnachweis: what the consumer was shown immediately before the
-- order (§ 312j Abs. 2 BGB), the button's label (Abs. 3), the documents by
-- hash, and the § 357a Abs. 2 Satz 1 Nr. 1 and Nr. 3 BGB facts the Wertersatz
-- verdict reads. `kanonisch` is the RFC 8785 JSON of the record and `sha256`
-- its hash; the CHECK ties the two so a stored hash cannot disagree with the
-- bytes it claims to cover.
CREATE TABLE bestellnachweise (
    id                                   UUID        PRIMARY KEY DEFAULT gen_random_uuid(),
    tenant                               TEXT        NOT NULL,
    partner                              TEXT        NOT NULL,
    endkunden_angebot_id                 UUID        NOT NULL,
    angebot_sha256                       TEXT        NOT NULL,
    angezeigte_informationen             JSONB       NOT NULL,
    angezeigte_informationen_sha256      TEXT        NOT NULL,
    button_beschriftung                  TEXT        NOT NULL,
    dokumente                            JSONB       NOT NULL,
    -- Art. 246a § 1 Abs. 2 Satz 1 Nr. 1 EGBGB (Widerrufsbelehrung) and Nr. 3
    -- (Wertersatz) shown before the order.
    belehrung_angezeigt                  BOOLEAN     NOT NULL,
    wertersatz_info_angezeigt            BOOLEAN     NOT NULL,
    -- § 357a Abs. 2 Satz 1 Nr. 1 BGB: the express request to start supply
    -- inside the Widerrufsfrist, with the hash of the text confirmed.
    lieferung_in_widerrufsfrist_verlangt BOOLEAN     NOT NULL,
    verlangen_text_sha256                TEXT
        CHECK (NOT lieferung_in_widerrufsfrist_verlangt OR verlangen_text_sha256 IS NOT NULL),
    verbraucher                          BOOLEAN     NOT NULL,
    kunde                                JSONB       NOT NULL,
    gewuenschter_lieferbeginn            DATE        NOT NULL,
    bestellt_am_gemeldet                 TIMESTAMPTZ NOT NULL,
    eingegangen_am                       TIMESTAMPTZ NOT NULL,
    kanal                                TEXT        NOT NULL CHECK (kanal IN (
                                             'WEBSITE','PORTAL_PARTNER','PORTAL'
                                         )),
    kanonisch                            BYTEA       NOT NULL,
    sha256                               TEXT        NOT NULL
        CHECK (sha256 = encode(sha256(kanonisch), 'hex')),
    created_at                           TIMESTAMPTZ NOT NULL DEFAULT now(),
    UNIQUE (tenant, id)
);

COMMENT ON COLUMN bestellnachweise.kunde IS
    'The ordering customer as declared on the order — personal data, retained '
    'for the contract''s retention class.';

CREATE INDEX bestellnachweise_tenant ON bestellnachweise (tenant, created_at DESC);

-- Six years from the year of receipt (§ 147 Abs. 1 Nr. 2, Abs. 3 AO).
CREATE TRIGGER bestellnachweise_nur_anfuegen
    BEFORE UPDATE OR DELETE ON bestellnachweise
    FOR EACH ROW EXECUTE FUNCTION nur_anfuegen_bis_ablauf('eingegangen_am', '6');

-- ── Versorgungsverträge (Individual Supply Contracts) ─────────────────────────

CREATE SEQUENCE vertrags_nr_seq;

CREATE TABLE versorgungsvertraege (
    id                      UUID        PRIMARY KEY DEFAULT gen_random_uuid(),
    customer_id               UUID        NOT NULL,
    rahmenvertrag_id        UUID,
    tenant                  TEXT        NOT NULL,
    vertrags_nr             TEXT        NOT NULL DEFAULT
                                'VV-' || to_char(heute(), 'YYYY') || '-' ||
                                lpad(nextval('vertrags_nr_seq')::TEXT, 8, '0')
                            CONSTRAINT vv_contract_number CHECK (vertrags_nr COLLATE "C" ~ '^[!-~]{1,64}$'),
    -- Which supply regime governs this contract. Every notice period below
    -- branches on it, so it is a stored fact rather than a derived guess.
    vertragsart             TEXT        NOT NULL DEFAULT 'SONDERVERTRAG' CHECK (vertragsart IN (
                                'GRUNDVERSORGUNG',  -- § 36 EnWG, StromGVV/GasGVV apply
                                'ERSATZVERSORGUNG', -- § 38 EnWG, ends after 3 months
                                'SONDERVERTRAG'     -- § 41b EnWG
                            )),
    status                  TEXT        NOT NULL DEFAULT 'ANGELEGT' CHECK (status IN (
                                'ANGELEGT',
                                'IN_BEARBEITUNG',
                                'TEILERFUELLUNG',
                                'AKTIV',
                                'ABGELEHNT',
                                'GEKÜNDIGT',
                                'ABGELAUFEN',
                                'STORNIERT',
                                -- withdrawn by the consumer (§ 355 BGB)
                                'WIDERRUFEN'
                            )),
    vertragsbeginn          DATE        NOT NULL,
    -- NULL = unbefristet. § 309 Nr. 9 lit. b BGB makes this the *only* lawful
    -- shape for a consumer contract after a tacit extension.
    vertragsende            DATE
                        CHECK (vertragsende IS NULL OR vertragsbeginn <= vertragsende),
    kundentyp               TEXT        NOT NULL,
    -- § 13 BGB: whether the Kunde concludes this contract as a Verbraucher —
    -- „zu Zwecken …, die überwiegend weder ihrer gewerblichen noch ihrer
    -- selbständigen beruflichen Tätigkeit zugerechnet werden können". A fact
    -- about the Rechtsgeschäft, so it lives on the contract and is neither
    -- `kundentyp` (a segment label) nor `kunden.haushaltskunde` (§ 3 Nr. 57
    -- EnWG, a consumption threshold). accountingd receives it with the
    -- Abrechnungskonto command and charges the § 288 Abs. 2 BGB rate and the
    -- Abs. 5 Pauschale only on `false`. NULL = not recorded, never read as
    -- either answer.
    verbraucher             BOOLEAN,
    -- § 41 EnWG Preisgarantie
    preisgarantie_bis       DATE,
    preisgarantie           JSONB,      -- BO4E Preisgarantie COM (synced with preisgarantie_bis)
    kuendigungsfrist_monate INTEGER     NOT NULL DEFAULT 1 CHECK (kuendigungsfrist_monate >= 0),
    -- §40b EnWG: chosen billing cadence. The supplier must offer monthly,
    -- quarterly and semi-annual billing in addition to the annual default;
    -- the customer's choice is a contract fact and drives the billingd
    -- billing-run worker.
    abrechnungszyklus       TEXT        NOT NULL DEFAULT 'JAEHRLICH' CHECK (abrechnungszyklus IN (
                                'MONATLICH','VIERTELJAEHRLICH','HALBJAEHRLICH','JAEHRLICH'
                            )),
    auto_renewal            BOOLEAN     NOT NULL DEFAULT false,
    -- 0 = extend into an unbefristeten Vertrag (§ 309 Nr. 9 lit. b BGB — the
    -- only lawful tacit extension of a consumer contract). > 0 = a further
    -- fixed term, permitted for business customers (§ 310 Abs. 1 BGB).
    renewal_monate          INTEGER     NOT NULL DEFAULT 0 CHECK (renewal_monate >= 0),
    -- The vertragsende whose advance Ankündigung has gone out. Compared against
    -- the current vertragsende, so each notice fires once per term rather than
    -- once per day.
    autoerneuerung_notif_fuer DATE,
    ablauf_notif_fuer         DATE,
    -- ── Kündigung ────────────────────────────────────────────────────────────
    -- The reason decides the notice period (see src/domain.rs), and § 41 Abs. 8
    -- Nr. 2 EnWG obliges the supplier to confirm receipt in Textform — recorded
    -- here so the obligation is auditable rather than assumed.
    kuendigung_grund        TEXT        CHECK (kuendigung_grund IS NULL OR kuendigung_grund IN (
                                'ORDENTLICH','SUPPLIER_ORDINARY','PREISANPASSUNG','UMZUG','LIEFERANTENWECHSEL'
                            )),
    kuendigung_eingang      DATE,
    kuendigung_zum          DATE,
    kuendigungsbestaetigung_am TIMESTAMPTZ,
    bundle_code             TEXT,
    standort_bezeichnung    TEXT,       -- e.g. "Werk Nord" for B2B site identification
    standort_adresse        JSONB,      -- BO4E Adresse of the supply address (PII)
    zahlungsziel_tage       INTEGER,    -- NULL = use kunden.zahlungsziel_tage
    erp_contract_id         TEXT,
    notizen                 TEXT,
    -- How the contract came about. `ONLINE` is the order route's alone
    -- (`pg::bestellungen`); the generic create route cannot write it.
    abschlussweg            TEXT        NOT NULL DEFAULT 'SONSTIG'
                                CHECK (abschlussweg IN ('ONLINE','SONSTIG')),
    bestellnachweis_id      UUID,
    -- The instant the contract came about — the Widerrufsfrist starts here
    -- (§ 356 Abs. 2 Nr. 2 BGB).
    vertragsschluss_am      TIMESTAMPTZ,
    created_at              TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at              TIMESTAMPTZ NOT NULL DEFAULT now(),
    completed_at            TIMESTAMPTZ,
    -- The credential that ended the contract before supply began — on
    -- `/stornieren` or by recording the Widerruf — and when.
    storniert_von           TEXT,
    storniert_am            TIMESTAMPTZ,
    CHECK ((storniert_von IS NULL) = (storniert_am IS NULL)),
    UNIQUE (tenant, vertrags_nr),
    -- § 312j Abs. 4 BGB: a consumer's online contract does not come about
    -- without the Bestellnachweis, so it cannot be stored without one.
    CONSTRAINT vv_online_verbraucher_nachweis CHECK (
        NOT (abschlussweg = 'ONLINE' AND verbraucher IS TRUE)
        OR (bestellnachweis_id IS NOT NULL AND vertragsschluss_am IS NOT NULL)
    ),
    UNIQUE (tenant, id),
    FOREIGN KEY (tenant, customer_id) REFERENCES kunden(tenant, id),
    FOREIGN KEY (tenant, customer_id, rahmenvertrag_id) REFERENCES rahmenvertraege(tenant, customer_id, id),
    FOREIGN KEY (tenant, bestellnachweis_id) REFERENCES bestellnachweise(tenant, id)
);

COMMENT ON COLUMN versorgungsvertraege.standort_adresse IS
    'BO4E Adresse of the supply location. Personal data — pseudonymised by the '
    'DSGVO Art. 17 erasure path together with the Kunde''s own master data.';

CREATE INDEX vv_kunden ON versorgungsvertraege (customer_id, tenant, status);
CREATE INDEX vv_rahmen ON versorgungsvertraege (rahmenvertrag_id) WHERE rahmenvertrag_id IS NOT NULL;
CREATE INDEX vv_status ON versorgungsvertraege (tenant, status)
    WHERE status IN ('ANGELEGT','IN_BEARBEITUNG','TEILERFUELLUNG','AKTIV','GEKÜNDIGT');
CREATE UNIQUE INDEX vv_erp_unique ON versorgungsvertraege (tenant, erp_contract_id)
    WHERE erp_contract_id IS NOT NULL;

-- ── Messstellenverträge (§ 9, § 10 MsbG) ──────────────────────────────────────
--
-- The contract a Messstellenbetreiber holds with the Anschlussnutzer or
-- Anschlussnehmer for one Messlokation. It lives here for the same reason
-- `aggregatorvertraege` does: it is Contract-context master data — parties,
-- notice period, validity window — that another service reads over HTTP and
-- keeps no copy of. `marktd` holds *market* data (Lokationen, Marktpartner,
-- Zuordnungen); a contract with a customer is not that.
--
-- WiM Strom Teil 1 Kap. 2.1.3 makes the Kündigung MSB a **contract-layer**
-- process between the two Messstellenbetreiber — the Netzbetreiber is not a
-- party and the Kündigung is not constitutive for the Wechsel. Every
-- Prüfschritt of `E_0200` is therefore a question about this row:
--
--   * `Z12` Ablehnung Vertragsbindung → the notice period, and the answer must
--     name the next admissible date. Derived from `kuendigungsfrist_monate` by
--     `domain::kuendigungsfrist`, not stored — one date to keep correct rather
--     than two.
--   * `Z34` Mehrfachkündigung and `Z29` kein Vertragsverhältnis mehr →
--     `kuendigung_zum` / `beendet_am`, plus the Kap. 2.2.3 table for a contract
--     already terminated.
--   * `ZC9` keine Zuordnung möglich → no row at all.
--
-- `customer_id` is optional: a gMSB serving a Messlokation under its statutory
-- Grundzuständigkeit (§ 3 MsbG) has no contract with a named customer, and a
-- required FK would force a phantom Kunde for every such Messlokation.
CREATE TABLE messstellenvertraege (
    id                      UUID        PRIMARY KEY DEFAULT gen_random_uuid(),
    tenant                  TEXT        NOT NULL,
    -- The Messlokation, as marktd names it. Not an FK: vertragd holds no
    -- Lokationsregister, and a contract may be recorded before the MeLo is.
    melo_id                 TEXT        NOT NULL,
    -- The MSB holding the contract — this deployment when it acts as MSBA.
    msb_mp_id               TEXT        NOT NULL,
    customer_id               UUID,
    vertragsbeginn          DATE        NOT NULL,
    kuendigungsfrist_monate INTEGER     NOT NULL DEFAULT 1
                            CHECK (kuendigungsfrist_monate >= 0),
    -- Set once a Kündigung has taken effect, by an MSBN in the customer's name
    -- or by the customer directly. Kap. 2.2.3: „Ein bereits wirksam gekündigtes
    -- Vertragsverhältnis kann nicht … durch eine schlichte Kündigung zu einem
    -- späteren Zeitpunkt wieder verlängert werden."
    kuendigung_zum          DATE,
    kuendigung_eingang      DATE,
    -- The earliest end the MSBA would still accept on an already terminated
    -- contract — Kap. 2.2.3 „Fall 1". NULL = the Vertragsende cannot move.
    frueher_moeglich        DATE,
    -- Set when the contract has ended; `Z29` rather than `Z12`.
    beendet_am              DATE,
    created_at              TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at              TIMESTAMPTZ NOT NULL DEFAULT now(),

    CONSTRAINT msv_dates_ordered CHECK (
        (kuendigung_zum IS NULL OR kuendigung_zum >= vertragsbeginn)
        AND (beendet_am IS NULL OR beendet_am >= vertragsbeginn)
    ),
    -- „Fall 1" is only meaningful against an existing Vertragsende and must be
    -- earlier than it — otherwise it is not a *früheres* Vertragsende.
    CONSTRAINT msv_frueher_is_earlier CHECK (
        frueher_moeglich IS NULL
        OR (kuendigung_zum IS NOT NULL AND frueher_moeglich < kuendigung_zum)
    ),
    FOREIGN KEY (tenant, customer_id) REFERENCES kunden(tenant, id)
);

COMMENT ON TABLE messstellenvertraege IS
    'The Messstellenbetriebsvertrag per Messlokation (§ 9, § 10 MsbG). Read by '
    'processd over HTTP to answer a WiM Kündigung MSB out of E_0200.';

-- One contract per MSB per Messlokation at any instant: two would let the
-- Kündigung answer depend on row order.
ALTER TABLE messstellenvertraege
    ADD CONSTRAINT msv_no_overlap EXCLUDE USING gist (
        tenant    WITH =,
        melo_id   WITH =,
        msb_mp_id WITH =,
        daterange(vertragsbeginn, COALESCE(beendet_am, kuendigung_zum), '[)') WITH &&
    );

-- A contract instance is its start date. The same MSB may hold successive
-- contracts at one Messlokation, so `PUT` keys on the term rather than on the
-- pair; without this index writing the later contract would overwrite the
-- earlier one's record instead of adding to it.
CREATE UNIQUE INDEX msv_instance
    ON messstellenvertraege (tenant, melo_id, msb_mp_id, vertragsbeginn);
CREATE INDEX msv_lookup ON messstellenvertraege (tenant, melo_id, msb_mp_id);
CREATE INDEX msv_kunde  ON messstellenvertraege (customer_id) WHERE customer_id IS NOT NULL;

-- ── Vertragskomponenten (Supply positions per commodity) ──────────────────────

CREATE TABLE vertragskomponenten (
    id                      UUID        PRIMARY KEY DEFAULT gen_random_uuid(),
    vertrag_id              UUID        NOT NULL,
    tenant                  TEXT        NOT NULL,
    sparte                  TEXT        NOT NULL CHECK (sparte IN (
                                'STROM','GAS','WAERME','SOLAR','EEG','EINSPEISUNG',
                                'WAERMEPUMPE','WALLBOX','HEMS','EMOBILITY','ENERGIEDIENSTLEISTUNG'
                            )),
    malo_id                 TEXT,
    melo_id                 TEXT,
    lf_mp_id                TEXT        NOT NULL,
    nb_mp_id                TEXT,
    -- The Bilanzkreis this supply runs in, the Lieferant's choice per
    -- contract: an X- or Y-type EIC for Strom, the Marktgebietsverantwortlicher's
    -- code for Gas (`domain::pruefe_bilanzkreis` checks the EIC's check
    -- character). NULL leaves it to processd's single `standard`
    -- `[[lf.bilanzkreise]]` entry, which refuses the Anmeldung when there is
    -- none (UTILMD AHB Strom 2.2 Kap. 5.3 makes it Muss on a 55001).
    bilanzkreis             TEXT        CHECK (bilanzkreis IS NULL OR (
                                sparte IN ('STROM','GAS') AND bilanzkreis <> ''
                                AND (sparte <> 'STROM' OR bilanzkreis ~ '^[A-Z0-9]{2}[XY][A-Z0-9-]{12}[A-Z0-9]$'))),
    lieferbeginn            DATE        NOT NULL,
    lieferende              DATE
                        CHECK (lieferende IS NULL OR lieferbeginn <= lieferende),
    status                  TEXT        NOT NULL DEFAULT 'ANGELEGT' CHECK (status IN (
                                'ANGELEGT','ANGEMELDET','BESTAETIGT',
                                'AKTIV','BEENDET','ABGELEHNT','STORNIERT'
                            )),
    CHECK (status <> 'BEENDET' OR (lieferende IS NOT NULL
           AND lieferende BETWEEN DATE '0001-01-01' AND DATE '9999-12-31')),
    mako_process_id         TEXT,
    abgelehnt_erc           TEXT,
    abgelehnt_reason        TEXT,
    -- edmd reading-order id for the Beginn-/Schlussablesung (GPKE
    -- Ablesesteuerung) — the trail from a Schlussrechnung back to its reading.
    ablese_auftrag_id       UUID,
    -- The annual consumption the tariff was agreed against, in kWh.
    --
    -- A contract fact, not a measurement: a Preisstaffel is selected by the
    -- *expected* year, which is what the parties agreed and what the offer was
    -- priced on, and it does not move when a billing period comes in above or
    -- below it. `billingd` reads it through the product slices and picks the
    -- Staffel with it; a flat-priced product ignores it, and a tiered one
    -- without it is refused rather than billed at an arbitrary tier.
    jahresverbrauch_kwh     NUMERIC(14,3)
                        CHECK (jahresverbrauch_kwh IS NULL OR jahresverbrauch_kwh >= 0),
    -- ── The contract facts a GeLi Gas Anmeldung NN 44001 states ─────────────
    -- UTILMD AHB Gas 1.2 Kap. 5.6 makes each Muss; a GAS component registered
    -- at the NB is refused on creation without them (`domain`, `outbound`).
    -- Why the supply begins: the Anmeldung's `SG4 STS+7` Transaktionsgrund —
    -- on the 44001 `E03` / `E01` / `E02` / `ZD2` (S. 45), which also decides the
    -- Mindestvorlauffrist; on the Strom 55001 `E03` / `E01` alone (UTILMD AHB
    -- Strom 2.2 Kap. 8.2, S. 73).
    lieferbeginn_anlass     TEXT        CHECK (lieferbeginn_anlass IS NULL OR lieferbeginn_anlass IN (
                                'WECHSEL','UMZUG','NEUANLAGE','ENDE_ERSATZVERSORGUNG'
                            )),
    -- `SG10 CAV+Z74` Netznutzungsvertrag (S. 52).
    netznutzungsvertrag     TEXT        CHECK (netznutzungsvertrag IS NULL OR netznutzungsvertrag IN (
                                'KUNDE_NB','LIEFERANT_NB'
                            )),
    -- `SG10 CAV+Z73` Zahlung der Netznutzung; the Kunde pays only under his own
    -- Netznutzungsvertrag (Bedingung [216]).
    netznutzung_zahler      TEXT        CHECK (netznutzung_zahler IS NULL OR netznutzung_zahler IN (
                                'KUNDE','LIEFERANT'
                            )),
    -- `SG8 SEQ+Z12 QTY+Z16` Gemeinderabatt in Prozent: ≥ 0, ≤ 10, two
    -- Nachkommastellen (Bedingungen [902], [938], [930], S. 55).
    gemeinderabatt_prozent  NUMERIC(4,2)
                        CHECK (gemeinderabatt_prozent IS NULL
                               OR gemeinderabatt_prozent BETWEEN 0 AND 10),
    -- ── What a Strom Anmeldung 55001 states about the Kunde ──────────────────
    -- UTILMD AHB Strom 2.2 Kap. 8.2 makes each Muss; a component registered at
    -- the NB under `start-supply` is refused on creation without them.
    -- `SG8 SEQ+Z75 CCI+Z61` Grundlage zur Verringerung der Umlagen nach EnFG
    -- (S. 85).
    enfg_grundlage          TEXT        CHECK (enfg_grundlage IS NULL OR enfg_grundlage IN (
                                'ZF9','ZG0','ZG1'
                            )),
    -- `SG10 CAV` Grund der Privilegierung nach EnFG — beside `ZF9` only
    -- (Bedingung [463]).
    enfg_grund              TEXT        CHECK (enfg_grund IS NULL OR enfg_grund IN (
                                'ZU5','ZU6','ZU7','ZU8','ZU9','ZV0','ZV1','ZV2','ZV3'
                            )),
    CHECK ((enfg_grund IS NOT NULL) = (enfg_grundlage IS NOT DISTINCT FROM 'ZF9')),
    CHECK (netznutzung_zahler IS DISTINCT FROM 'KUNDE' OR netznutzungsvertrag = 'KUNDE_NB'),
    -- ── The previous supplier and the Kündigung sent on the customer's behalf
    -- GPKE Teil 2 Kap. 1.2 (55016) / GeLi Gas Anlage Kap. 3.1 (44016). The
    -- Vollmacht is held, not sent („im Regelfall auf den Versand von
    -- Vollmachten zu verzichten", GPKE Teil 1 Kap. 5, S. 25): its date and the
    -- front end's reference are the proof.
    vorversorger_mp_id        TEXT        CHECK (vorversorger_mp_id IS NULL OR vorversorger_mp_id ~ '^[0-9]{13}$'),
    -- `SG12 RFF+Z01` Kundennummer beim Altlieferanten — on a 44016 only; the
    -- 55016 carries none (GPKE Teil 2 Kap. 1.2.2 Nr. 1, S. 9).
    vorversorger_kundennummer TEXT        CHECK (vorversorger_kundennummer IS NULL
                                  OR char_length(vorversorger_kundennummer) BETWEEN 1 AND 35),
    vollmacht_erteilt_am      DATE,
    vollmacht_referenz        TEXT        CHECK (vollmacht_referenz IS NULL
                                  OR char_length(vollmacht_referenz) BETWEEN 1 AND 256),
    kuendigung_status         TEXT        CHECK (kuendigung_status IS NULL OR kuendigung_status IN (
                                  'AUSSTEHEND','BESTAETIGT','ABGELEHNT','FRIST_ABGELAUFEN',
                                  'FREIGEGEBEN','ZURUECKGEZOGEN','STORNIERT'
                              )),
    -- The requested end of the old contract (`SG4 DTM+93`).
    kuendigung_zum            DATE,
    -- The end the old supplier confirmed, while that confirmation stands:
    -- NULL once the Kündigung is refused or its Stornierung confirmed.
    kuendigung_bestaetigt_zum DATE,
    kuendigung_process_id     TEXT,
    kuendigung_antwortcode    TEXT,
    kuendigung_codeliste      TEXT,
    -- The Lieferbeginn call held while the Kündigung is answered — the
    -- processd body the contract's insert assembled, enqueued unchanged (its
    -- date moved to the confirmed end where that is later) on release.
    kuendigung_wartende_anmeldung JSONB,
    -- Who released or withdrew a held Anmeldung, and when.
    kuendigung_aktor          TEXT,
    kuendigung_aktion_am      TIMESTAMPTZ,
    CHECK (kuendigung_status IS NULL
           OR (vorversorger_mp_id IS NOT NULL AND vollmacht_erteilt_am IS NOT NULL
               AND vollmacht_referenz IS NOT NULL AND kuendigung_zum IS NOT NULL)),
    -- The Anmeldung is held while the Kündigung is `AUSSTEHEND`. Afterwards
    -- both can be with the market at once: a confirmed Kündigung, or one
    -- whose Antwortfrist lapsed unanswered, beside the Anmeldung it released.
    CHECK (mako_process_id IS NULL OR kuendigung_status IS DISTINCT FROM 'AUSSTEHEND'),
    -- One mark per market process of this component that was with its
    -- receiver when the contract ended the component — the Stornierung of
    -- the contract withdraws no market process, so a person has to.
    -- `storno_anmeldung` names the Anmeldung (`mako_process_id`),
    -- `storno_kuendigung` the Kündigung beim Vorversorger
    -- (`kuendigung_process_id`); a component can carry both.
    -- `OFFEN` — no answer yet, the process is to be storniert; `BESTAETIGT` —
    -- the receiver confirmed it, so the Marktlokation is zugeordnet with no
    -- contract (Anmeldung) or the old supply contract ends with no new one
    -- (Kündigung); `BEENDET` — the receiver refused it or confirmed its
    -- Stornierung, nothing is left to do.
    storno_anmeldung          TEXT        CHECK (storno_anmeldung IS NULL
                                  OR storno_anmeldung IN ('OFFEN','BESTAETIGT','BEENDET')),
    storno_kuendigung         TEXT        CHECK (storno_kuendigung IS NULL
                                  OR storno_kuendigung IN ('OFFEN','BESTAETIGT','BEENDET')),
    CHECK (storno_anmeldung IS NULL
           OR (status = 'STORNIERT' AND mako_process_id IS NOT NULL)),
    CHECK (storno_kuendigung IS NULL
           OR (status = 'STORNIERT' AND kuendigung_process_id IS NOT NULL)),
    -- Set when the Netzbetreiber ended this supplier's Zuordnung: the PID of
    -- the Meldung (55037 / 44037) the Lieferende was taken from.
    zuordnungsende_quelle     TEXT        CHECK (zuordnungsende_quelle IS NULL
                                  OR zuordnungsende_quelle IN ('55037','44037')),
    order_item_id           TEXT CHECK (length(trim(order_item_id)) > 0 AND length(order_item_id) <= 64),
    UNIQUE (vertrag_id,order_item_id),
    sharing_community_id    TEXT,
    fulfillment_data        JSONB,
    created_at              TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at              TIMESTAMPTZ NOT NULL DEFAULT now(),
    UNIQUE (tenant, id),
    FOREIGN KEY (tenant, vertrag_id) REFERENCES versorgungsvertraege(tenant, id) ON DELETE CASCADE
);

CREATE INDEX komp_vertrag  ON vertragskomponenten (vertrag_id);
CREATE INDEX komp_malo     ON vertragskomponenten (tenant, malo_id) WHERE malo_id IS NOT NULL;
CREATE INDEX komp_status   ON vertragskomponenten (tenant, status, sparte)
    WHERE status IN ('ANGELEGT','ANGEMELDET');
CREATE UNIQUE INDEX komp_prozess ON vertragskomponenten (tenant, mako_process_id)
    WHERE mako_process_id IS NOT NULL;
CREATE UNIQUE INDEX komp_kuendigung_prozess ON vertragskomponenten (tenant, kuendigung_process_id)
    WHERE kuendigung_process_id IS NOT NULL;

-- ── Ersatzversorgung opened from the Netzbetreiber's Zuordnung ──────────────
--
-- One row per Zuordnung a 55013/44013 announced and this E/G accepted as
-- Ersatzversorgung: its key makes a redelivered outcome open nothing twice.
CREATE TABLE ersatzversorgung_eroeffnungen (
    tenant           TEXT        NOT NULL,
    malo_id          TEXT        NOT NULL,
    zuordnungsbeginn DATE        NOT NULL,
    vertrag_id       UUID        NOT NULL,
    created_at       TIMESTAMPTZ NOT NULL DEFAULT now(),
    PRIMARY KEY (tenant, malo_id, zuordnungsbeginn),
    FOREIGN KEY (tenant, vertrag_id) REFERENCES versorgungsvertraege(tenant, id) ON DELETE CASCADE
);

-- ── Produktzuordnung je Komponente (valid-time) ──────────────────────────────
--
-- Which product a supply component is on, over time. This is a **contract**
-- fact: agreeing it is a Tarifwechsel, governed by § 41 Abs. 5 EnWG and by the
-- contract's Preisgarantie, and it is decided here — so it is stored here, once.
--
-- Storing it twice — a current-value `product_code` on the component plus an
-- asynchronously delivered projection in `productd.customer_products` — lets
-- the contract say one product while billing still prices the other, for as
-- long as the projection lags. The slice and the contract change commit in the
-- same transaction, so there is nothing to reconcile.
--
-- ## Half-open ranges
--
-- `[gueltig_von, gueltig_bis)` — `gueltig_bis` is the first day **not** covered,
-- NULL means open-ended. That is what makes consecutive slices tile a billing
-- period exactly: a Tarifwechsel on the 15th ends the old slice and starts the
-- new one on the *same* date, and no day belongs to both.
--
-- ## A future-dated Tarifwechsel is just a future slice
--
-- There is no "pending" state and nothing to apply on the Wirksamkeit date. The
-- slice already says when it starts; a reader asking for a date before it
-- simply does not see it.

CREATE TABLE komponenten_produkte (
    id            UUID        PRIMARY KEY DEFAULT gen_random_uuid(),
    tenant        TEXT        NOT NULL,
    komp_id       UUID        NOT NULL,
    product_code  TEXT        NOT NULL,
    gueltig_von   DATE        NOT NULL,
    gueltig_bis   DATE,       -- exclusive; NULL = open-ended
    -- Who brought this slice about.
    --
    -- § 41 Abs. 5 Satz 1 EnWG obliges the supplier to give notice of the
    -- *beabsichtigte Ausübung eines Rechts auf Änderung der Preise*, and Satz 4
    -- attaches the Sonderkündigungsrecht to the supplier exercising that right.
    -- A tariff the customer asked for is neither: announcing it as a change the
    -- supplier imposes tells the customer they may cancel when the law gives
    -- them no such right, and misstates who changed the contract.
    --
    -- The default is the stricter case, so a row written around the API owes
    -- the notice rather than escaping it. 'KUNDE' also covers the first slice
    -- of a contract: the customer chose that product when they signed.
    initiator TEXT NOT NULL DEFAULT 'LIEFERANT'
              CHECK (initiator IN ('LIEFERANT', 'KUNDE')),
    -- A revision keeps its delivery key on retries and gets a new one when its terms change.
    notice_id UUID NOT NULL DEFAULT gen_random_uuid(),
    preisanpassung_notif_sent BOOLEAN NOT NULL DEFAULT false,
    notif_versuche      INTEGER NOT NULL DEFAULT 0,
    notif_letzter_fehler TEXT,
    notif_letzter_versuch TIMESTAMPTZ,
    -- Price lines as announced, including any § 41 Abs. 6 EnWG pass-through.
    angekuendigte_preise JSONB,
    -- outputd retains the issued document under this reference.
    dokument_id   UUID,
    dokument_issued_at TIMESTAMPTZ,
    grund         TEXT,
    created_at    TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at    TIMESTAMPTZ NOT NULL DEFAULT now(),
    CONSTRAINT kp_range_nonempty CHECK (gueltig_bis IS NULL OR gueltig_von < gueltig_bis),
    CONSTRAINT kp_dokument_dated CHECK ((dokument_id IS NULL) = (dokument_issued_at IS NULL)),
    FOREIGN KEY (tenant, komp_id) REFERENCES vertragskomponenten(tenant, id) ON DELETE CASCADE
);

COMMENT ON TABLE komponenten_produkte IS
    'Valid-time product assignment per Vertragskomponente. Half-open '
    '[gueltig_von, gueltig_bis). The single source of truth for which product a '
    'MaLo is billed on; billingd reads the slices covering its billing period.';

-- Two products for one component on one day is not a state that should exist:
-- it either double-bills or picks arbitrarily.
ALTER TABLE komponenten_produkte
    ADD CONSTRAINT kp_no_overlap
    EXCLUDE USING gist (
        komp_id WITH =,
        daterange(gueltig_von, gueltig_bis, '[)') WITH &&
    );

CREATE INDEX kp_komp    ON komponenten_produkte (komp_id, gueltig_von DESC);
CREATE INDEX kp_aktuell ON komponenten_produkte (komp_id) WHERE gueltig_bis IS NULL;
-- The § 41 Abs. 5 notice worker: supplier-initiated slices whose notice is
-- still owed — the ones ahead of their Wirksamkeit to announce, and the ones
-- already in force to report as a breach.
CREATE INDEX kp_notif   ON komponenten_produkte (tenant, gueltig_von)
    WHERE preisanpassung_notif_sent = false AND initiator = 'LIEFERANT';

-- ── § 14a EnWG module state je Komponente (valid-time) ───────────────────────
--
-- Which BK8-22/010-A Netzentgelt modules the Anschlussnutzer holds for his
-- steuerbare Verbrauchseinrichtung: Modul 1 (pauschal) or Modul 2 (prozentual)
-- as the base, Modul 3 (zeitvariabel) beside Modul 1. billingd selects the
-- reductions it bills from this, never from the product alone. Stored as
-- recorded: a combination the Festlegung does not offer stays representable so
-- the billing engine refuses it rather than the record dropping a module.
-- Half-open [gueltig_von, gueltig_bis), as komponenten_produkte.
CREATE TABLE komponenten_sect14a (
    id            UUID        PRIMARY KEY DEFAULT gen_random_uuid(),
    tenant        TEXT        NOT NULL,
    komp_id       UUID        NOT NULL,
    module        TEXT[]      NOT NULL
                      CHECK (cardinality(module) > 0
                             AND module <@ ARRAY['MODUL_1', 'MODUL_2', 'MODUL_3']::TEXT[]),
    gueltig_von   DATE        NOT NULL,
    gueltig_bis   DATE,       -- exclusive; NULL = open-ended
    created_at    TIMESTAMPTZ NOT NULL DEFAULT now(),
    CONSTRAINT ks_range_nonempty CHECK (gueltig_bis IS NULL OR gueltig_von < gueltig_bis),
    CONSTRAINT ks_no_overlap EXCLUDE USING gist (
        komp_id WITH =,
        daterange(gueltig_von, gueltig_bis, '[)') WITH &&
    ),
    FOREIGN KEY (tenant, komp_id) REFERENCES vertragskomponenten(tenant, id) ON DELETE CASCADE
);

CREATE INDEX ks_komp ON komponenten_sect14a (komp_id, gueltig_von DESC);

-- ── Bestellungen and Widerrufe (online Vertragsschluss) ──────────────────────

-- One order per (partner, Idempotency-Key). `request_sha256` is compared on a
-- replay; `antwort` is the first answer, returned unchanged to a replay.
-- Only pending orders need a working copy of the ordering customer.
-- The signed-off record stays in bestellnachweise.
CREATE TABLE bestellungen (
    id                  UUID        PRIMARY KEY DEFAULT gen_random_uuid(),
    tenant              TEXT        NOT NULL,
    partner             TEXT        NOT NULL,
    idempotency_key     TEXT        NOT NULL,
    request_sha256      TEXT        NOT NULL,
    bestellreferenz     TEXT        NOT NULL,
    status              TEXT        NOT NULL CHECK (status IN (
                            'EINGEGANGEN','ANGENOMMEN','ABGELEHNT','WIDERRUFEN'
                        )),
    bestellnachweis_id  UUID        NOT NULL,
    vertrag_id          UUID,
    auftrag             JSONB       NOT NULL,
    angebot             JSONB       NOT NULL,
    -- The operator's own credit-check reference under `mit_annahme`: stored, never read.
    bonitaet_ref        TEXT,
    ablehnungsgrund     TEXT,
    antwort             JSONB       NOT NULL,
    antwort_status      INTEGER     NOT NULL,
    created_at          TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at          TIMESTAMPTZ NOT NULL DEFAULT now(),
    CHECK ((status = 'EINGEGANGEN') = (auftrag ? 'kunde')),
    UNIQUE (tenant, partner, idempotency_key),
    CHECK ((status = 'ANGENOMMEN') = (vertrag_id IS NOT NULL) OR status = 'WIDERRUFEN'),
    UNIQUE (tenant, id),
    FOREIGN KEY (tenant, bestellnachweis_id) REFERENCES bestellnachweise(tenant, id),
    FOREIGN KEY (tenant, vertrag_id) REFERENCES versorgungsvertraege(tenant, id)
);

CREATE INDEX bestellungen_vertrag ON bestellungen (tenant, vertrag_id) WHERE vertrag_id IS NOT NULL;

-- A Widerruf as received (§ 356a Abs. 2 BGB data), with the Frist it was
-- decided against, stored as decided.
CREATE TABLE widerrufe (
    id                    UUID        PRIMARY KEY DEFAULT gen_random_uuid(),
    tenant                TEXT        NOT NULL,
    vertrag_id            UUID,
    bestellung_id         UUID,
    kanal                 TEXT        NOT NULL CHECK (kanal IN (
                              'WIDERRUFSFUNKTION','EMAIL','BRIEF','SONSTIG'
                          )),
    -- § 355 Abs. 1 Satz 5 BGB: the sending decides timeliness.
    abgesendet_am         TIMESTAMPTZ NOT NULL,
    eingegangen_am        TIMESTAMPTZ NOT NULL,
    erklaerung            JSONB       NOT NULL,
    -- The Frist decided against; all three NULL for the Widerruf of an order
    -- not yet accepted, against which no Frist runs (no Vertragsschluss).
    frist_beginn          DATE,
    frist_ende            DATE,
    erloeschen            DATE,
    rechtzeitig           BOOLEAN     NOT NULL,
    wirkung               TEXT        CHECK (wirkung IS NULL OR wirkung IN (
                              'STORNIERT','LIEFERENDE','BESTELLUNG_GESCHLOSSEN'
                          )),
    lieferende            DATE,
    -- § 357a Abs. 2 Satz 1 BGB; NULL before Lieferbeginn (nothing delivered).
    wertersatz_geschuldet BOOLEAN,
    created_at            TIMESTAMPTZ NOT NULL DEFAULT now(),
    CHECK ((vertrag_id IS NULL) <> (bestellung_id IS NULL)),
    CHECK (vertrag_id IS NULL OR (frist_ende IS NOT NULL AND erloeschen IS NOT NULL)),
    CHECK (rechtzeitig = (wirkung IS NOT NULL)),
    FOREIGN KEY (tenant, vertrag_id) REFERENCES versorgungsvertraege(tenant, id),
    FOREIGN KEY (tenant, bestellung_id) REFERENCES bestellungen(tenant, id)
);

-- A second timely Widerruf of the same contract is answered with the first.
CREATE UNIQUE INDEX widerrufe_vertrag_einmal ON widerrufe (tenant, vertrag_id)
    WHERE rechtzeitig AND vertrag_id IS NOT NULL;
CREATE UNIQUE INDEX widerrufe_bestellung_einmal ON widerrufe (tenant, bestellung_id)
    WHERE rechtzeitig AND bestellung_id IS NOT NULL;

-- A concluded order belongs to its contract owner. Before acceptance only
-- an existing customer verified when the order was submitted can be linked.
CREATE VIEW checkout_ownership AS
SELECT b.tenant, b.id AS bestellung_id, b.status, b.vertrag_id, n.id AS nachweis_id,
       COALESCE(v.customer_id, (n.kunde->>'customer_id')::uuid) AS customer_id
  FROM bestellungen b
  JOIN bestellnachweise n ON n.tenant=b.tenant AND n.id=b.bestellnachweis_id
  LEFT JOIN versorgungsvertraege v ON v.tenant=b.tenant AND v.id=b.vertrag_id;

-- Six years from the year of receipt (§ 147 Abs. 1 Nr. 2, Abs. 3 AO).
CREATE TRIGGER widerrufe_nur_anfuegen
    BEFORE UPDATE OR DELETE ON widerrufe
    FOR EACH ROW EXECUTE FUNCTION nur_anfuegen_bis_ablauf('eingegangen_am', '6');

-- ── CloudEvent inbox (idempotent) ─────────────────────────────────────────────

CREATE TABLE received_events (
    tenant      TEXT        NOT NULL,
    source      TEXT        NOT NULL CHECK (source <> ''),
    event_id    TEXT        NOT NULL CHECK (char_length(event_id) BETWEEN 1 AND 256),
    body_digest BYTEA       NOT NULL CHECK (octet_length(body_digest) = 32),
    received_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    PRIMARY KEY (tenant, source, event_id)
);

CREATE INDEX received_events_age ON received_events (received_at);

-- ── GDPR Art. 17 anonymization log (INSERT-only) ──────────────────────────────

CREATE TABLE anonymization_log (
    id              UUID        PRIMARY KEY DEFAULT gen_random_uuid(),
    tenant          TEXT        NOT NULL,
    customer_id       UUID        NOT NULL,    -- no FK — kunden row may be deleted
    anonymized_fields TEXT[]    NOT NULL,
    requested_by    TEXT        NOT NULL,
    request_reason  TEXT,
    retention_basis TEXT,
    correspondence_until DATE,
    anonymized_at   TIMESTAMPTZ NOT NULL DEFAULT clock_timestamp(),
    CHECK ((retention_basis IS NULL) = (correspondence_until IS NULL))
);

CREATE TRIGGER anonymization_log_nur_anfuegen
    BEFORE UPDATE OR DELETE ON anonymization_log
    FOR EACH ROW EXECUTE FUNCTION nur_anfuegen();

COMMENT ON TABLE anonymization_log IS
    'GDPR Art. 17 erasure audit trail. INSERT-only. '
    'Proves compliance per GDPR Art. 5(2) accountability.';

CREATE INDEX anon_log_kunde      ON anonymization_log (customer_id);
CREATE INDEX anon_log_tenant_time ON anonymization_log (tenant, anonymized_at DESC);

-- ── Preisgarantie override audit trail ───────────────────────────────────────

CREATE TABLE preisgarantie_override_log (
    id                  UUID        PRIMARY KEY DEFAULT gen_random_uuid(),
    tenant              TEXT        NOT NULL,
    vertrag_id          UUID        NOT NULL,
    komp_id             UUID        NOT NULL,
    preisgarantie_bis   DATE        NOT NULL,
    wirksamkeit         DATE        NOT NULL,
    old_product_code    TEXT        NOT NULL,
    new_product_code    TEXT        NOT NULL,
    operator_identity   TEXT        NOT NULL,
    override_reason     TEXT,
    overridden_at       TIMESTAMPTZ NOT NULL DEFAULT now()
);

CREATE TRIGGER preisgarantie_override_log_nur_anfuegen
    BEFORE UPDATE OR DELETE ON preisgarantie_override_log
    FOR EACH ROW EXECUTE FUNCTION nur_anfuegen();

COMMENT ON TABLE preisgarantie_override_log IS
    'Audit trail for a Preisgarantie bypass (override_preisgarantie=true). '
    'Every override must be justifiable. INSERT-only.';

CREATE INDEX pg_override_vertrag    ON preisgarantie_override_log (vertrag_id);
CREATE INDEX pg_override_tenant_time ON preisgarantie_override_log (tenant, overridden_at DESC);

-- ── Aggregatorverträge (§41e EnWG) ───────────────────────────────────────────
--
-- Contracts between an Aggregator (VPP operator) and the operator of a
-- generation plant or a Letztverbraucher, per §41e EnWG — the German
-- transposition of Art. 17 RL (EU) 2019/944 ("Demand response through
-- aggregation").
--
-- This is Contract-context master data: parties, agreed capacity price, and
-- validity window. `billingd` reads it over HTTP when settling a dispatch; it
-- owns no copy. The dispatch idempotency guard (`vpp_dispatch_ledger`) stays in
-- `billingd` because it references `billing_records`.

CREATE TABLE aggregatorvertraege (
    id                          UUID        PRIMARY KEY DEFAULT gen_random_uuid(),
    tenant                      TEXT        NOT NULL,
    -- SteuerbareRessource-ID (C…) or NeLo-ID from marktd
    sr_id                       TEXT        NOT NULL,
    -- Operator-assigned VPP portfolio identifier
    vpp_id                      TEXT        NOT NULL,
    malo_id                     TEXT        NOT NULL,
    -- Aggregator market-partner ID (the invoicing party)
    aggregator_mp_id            TEXT        NOT NULL,
    -- Agreed Einsatzkosten in EUR/kWh
    capacity_price_eur_per_kwh  NUMERIC(12, 6) NOT NULL
                                CHECK (capacity_price_eur_per_kwh >= 0),
    vertragsbeginn              DATE        NOT NULL,
    -- Strictly less: the no-overlap constraint below reads the term as the
    -- half-open range [beginn, ende), so beginn = ende is an empty range — a
    -- contract that is never in force, and that overlaps nothing.
    vertragsende                DATE
                                CHECK (vertragsende IS NULL OR vertragsbeginn < vertragsende),
    customer_id                   UUID,
    created_at                  TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at                  TIMESTAMPTZ NOT NULL DEFAULT now(),
    UNIQUE (tenant, sr_id, vertragsbeginn),
    FOREIGN KEY (tenant, customer_id) REFERENCES kunden(tenant, id)
);

COMMENT ON TABLE aggregatorvertraege IS
    '§41e EnWG Aggregatorvertrag (Art. 17 RL (EU) 2019/944 demand response '
    'through aggregation): SR-ID -> agreed capacity price and validity. '
    'Read by billingd when settling de.mako.vpp.dispatch.confirmed.';

CREATE INDEX agg_sr_tenant ON aggregatorvertraege (tenant, sr_id, vertragsbeginn DESC);
CREATE INDEX agg_kunde     ON aggregatorvertraege (customer_id) WHERE customer_id IS NOT NULL;

-- Only one Aggregatorvertrag may be active per SR at any instant.
CREATE EXTENSION IF NOT EXISTS btree_gist;
ALTER TABLE aggregatorvertraege
    ADD CONSTRAINT agg_no_overlap
    EXCLUDE USING gist (
        tenant WITH =,
        sr_id  WITH =,
        daterange(vertragsbeginn, vertragsende, '[)') WITH &&
    );

CREATE TABLE konto_orders (
    tenant TEXT NOT NULL,
    reference TEXT NOT NULL,
    account TEXT NOT NULL,
    digest TEXT NOT NULL,
    PRIMARY KEY (tenant, reference)
);

CREATE TABLE konto_order_items (
    tenant TEXT NOT NULL,
    reference TEXT NOT NULL,
    item_id TEXT NOT NULL,
    action TEXT NOT NULL CHECK (action IN ('suspend','resume')),
    product TEXT NOT NULL,
    component TEXT,
    contract TEXT,
    binding_id TEXT,
    malo_id TEXT,
    legal_evidence JSONB,
    sector_case UUID,
    sector_process UUID,
    linked_by TEXT,
    linked_at TIMESTAMPTZ,
    executed_at TIMESTAMPTZ,
    restored_at TIMESTAMPTZ,
    restoration_process UUID,
    UNIQUE (tenant, sector_case),
    UNIQUE (tenant, sector_process),
    UNIQUE (tenant, restoration_process),
    state TEXT NOT NULL CHECK (state IN ('held','rejected','completed','cancelled','failed')),
    reason TEXT,
    original_reference TEXT,
    original_item_id TEXT,
    PRIMARY KEY (tenant, reference, item_id),
    FOREIGN KEY (tenant, reference) REFERENCES konto_orders ON DELETE CASCADE,
    FOREIGN KEY (tenant, original_reference, original_item_id) REFERENCES konto_order_items (tenant,reference,item_id),
    CHECK ((original_reference IS NULL) = (original_item_id IS NULL)),
    CHECK (original_reference IS NULL OR action='resume'),
    CHECK (action<>'resume' OR state<>'completed' OR original_reference IS NOT NULL),
    CHECK (num_nonnulls(sector_case,sector_process,linked_by,linked_at) IN (0,4)),
    CHECK (sector_case IS NULL OR (action='suspend' AND binding_id IS NOT NULL AND legal_evidence IS NOT NULL
       AND (state='completed' OR (state='held' AND reason IS NOT DISTINCT FROM 'physical_outcome_required')
         OR (state IN ('failed','rejected','cancelled') AND reason IS NOT DISTINCT FROM 'supplier_not_executed')))),
    CHECK ((state='completed' AND action='suspend') = (executed_at IS NOT NULL)),
    CHECK (executed_at IS NULL OR sector_case IS NOT NULL),
    CHECK ((restored_at IS NULL) = (restoration_process IS NULL)),
    CHECK (restored_at IS NULL OR (executed_at IS NOT NULL AND restored_at >= executed_at)),
    CHECK (state NOT IN ('cancelled','failed') OR action = 'suspend'),
    CHECK (binding_id IS NULL OR (component IS NOT NULL AND contract IS NOT NULL AND malo_id IS NOT NULL))
);
CREATE INDEX konto_suspended_sites ON konto_order_items (tenant, product, component)
    WHERE action='suspend' AND component IS NOT NULL;

-- The last account-holder@1 statement konto acknowledged per customer and
-- account, so a statement is sent again only when its content changes. The
-- components column is the set of supply components it covered, and
-- customer_seen the kunden.updated_at it was built from: a component absent
-- from every row, or a customer row that moved, makes the customer due.
-- Equality, not a later-than test against sent_at, because an update that
-- committed after a round read the row can carry an older updated_at.
CREATE TABLE konto_holder_statements (
    tenant      TEXT NOT NULL,
    customer_id UUID NOT NULL,
    account     TEXT NOT NULL,
    components  UUID[] NOT NULL,
    customer_seen TIMESTAMPTZ NOT NULL,
    digest      TEXT,
    refusal     TEXT,
    sent_at     TIMESTAMPTZ NOT NULL DEFAULT clock_timestamp(),
    PRIMARY KEY (tenant, customer_id, account),
    CHECK ((digest IS NULL) <> (refusal IS NULL))
);
