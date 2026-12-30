-- ── billingd schema — Energy Billing Engine ──────────────────────────────────
--
-- `billing_records`: append-only audit log of every issued document.
--   Full rubo4e::current::Rechnung JSONB plus the EN 16931 semantic model, for
--   § 14b UStG / § 147 AO / GoBD. An invoice is a Buchungsbeleg: **8 years**,
--   reduced from 10 by BEG IV with effect from 01.01.2025. GoBD additionally
--   requires Unveraenderbarkeit, which is why an issued row is never rewritten
--   — see the `outcome` guard on the upsert in `pg::insert_billing_record`.
--   Covers Einzelrechnung, Storno/Korrektur chains, B2B Sammelrechnungen,
--   § 42b GGV bundles and § 41e VPP settlements.
--
-- `invoice_number_series`: § 14 Abs. 4 Nr. 4 UStG fortlaufende Rechnungsnummer.
-- `billing_run_log`: § 40b EnWG monthly batch-run audit.
-- `abrechnungsinfo_log`: § 40b Abs. 3 EnWG monthly info dispatch claim.
-- `vpp_dispatch_ledger`: idempotency guard for de.mako.vpp.dispatch.confirmed.

-- ── § 14 Abs. 4 Nr. 4 UStG — the number series ───────────────────────────────
--
-- The law wants a **fortlaufende Nummer, einmalig vergeben**. Deriving one from
-- the billed facts (`BILL-{malo}-{product}-{period_from}`) satisfies neither:
-- it is not sequential, and — the defect that made the documented
-- Storno-und-Neuberechnung flow impossible — re-billing a cancelled period
-- produced the *same* string as the cancelled original, which
-- `br_unique_rechnungsnummer` refuses. The store told callers to do something
-- the store forbade.
--
-- One counter per (tenant, series, year): `RE` ordinary invoice, `SR`
-- consolidated document, `ST` Storno/Korrektur, `VG` § 41e Gutschrift. Numbers
-- render as `RE-2026-000123`.
--
-- Gaps are legal and expected — a number is allocated before the engine runs,
-- so a refused calculation burns one (UStAE 14.5 Abs. 11: a lückenlose Abfolge
-- is not required, only that no number is issued twice).

-- ── Business dates ───────────────────────────────────────────────────────────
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


CREATE TABLE invoice_number_series (
    tenant      TEXT     NOT NULL,
    series      TEXT     NOT NULL,
    year        SMALLINT NOT NULL,
    -- The most recently issued value; the next allocation returns this + 1.
    last_value  BIGINT   NOT NULL,
    updated_at  TIMESTAMPTZ NOT NULL DEFAULT now(),
    PRIMARY KEY (tenant, series, year)
);

COMMENT ON TABLE invoice_number_series IS
    '§ 14 Abs. 4 Nr. 4 UStG: per-tenant, per-series, per-year counter behind the '
    'fortlaufende Rechnungsnummer. Allocation is an upsert returning last_value, '
    'so concurrent runs serialise on the row and never issue a number twice.';

-- ── Invoice records ───────────────────────────────────────────────────────────

CREATE TABLE billing_records (
    id                  UUID        PRIMARY KEY DEFAULT gen_random_uuid(),
    malo_id             TEXT        NOT NULL,
    -- vertragd's contract number the invoice was made for (its id where the
    -- contract has none). A Marktlokation outlives its customers, so this and
    -- not `malo_id` says whose invoice it is. NULL = billed without a contract
    -- (a GGV participant, a VPP settlement, a consolidated document).
    vertrags_nr         TEXT,
    lf_mp_id            TEXT        NOT NULL,
    product_code        TEXT        NOT NULL,
    -- Billing calculation template; determines which billingd calculator is invoked
    category            TEXT        NOT NULL CHECK (category IN (
                            'STROM', 'GAS', 'WAERME', 'WASSER', 'SOLAR', 'EEG',
                            'EINSPEISUNG', 'WAERMEPUMPE', 'WALLBOX', 'HEMS',
                            'EMOBILITY', 'ENERGIEDIENSTLEISTUNG', 'SHARING',
                            'SAMMEL', 'VPP', 'TARIFWECHSEL'
                        )),
    -- § 14 Abs. 4 Nr. 4 UStG: the invoice number is einmalig. Enforced by
    -- `br_unique_rechnungsnummer` rather than left to the JSONB, so a
    -- collision is a database error at write time and not a finding an
    -- auditor makes years later.
    rechnungsnummer     TEXT        NOT NULL,
    period_from         DATE        NOT NULL,
    period_to           DATE        NOT NULL,

    -- Full rubo4e::current::Rechnung JSONB (§ 14b UStG / § 147 AO: 8 years)
    rechnung_json       JSONB       NOT NULL,
    rated_charges       JSONB       NOT NULL DEFAULT '[]' CHECK (jsonb_typeof(rated_charges) = 'array'),
    bo4e_version        TEXT        NOT NULL DEFAULT '202607.1.0',
    -- EN 16931 semantic invoice model (serde JSON) — the source for XRechnung /
    -- CII / PEPPOL-UBL rendering, mapped at bill time with full per-line VAT.
    en16931_json        JSONB,
    -- Why this record carries no `en16931_json`, when the reason is a property
    -- of the invoice rather than a missing step. Today one reason exists: a
    -- document mixing a not-subject-to-VAT line (EN 16931 category `O` — a
    -- hoheitliche Abwassergebühr) with any other category, which BR-O-11 ff.
    -- forbid. The paper invoice is lawful and still issued; there is simply no
    -- valid e-invoice of it, and the render endpoints say so instead of
    -- telling the operator to re-run a calculation that would refuse again.
    en16931_blocked     TEXT,
    -- What kind of document this is. A GEBUEHRENBESCHEID fixes a public-law
    -- Gebühr (EN 16931 category `O`), issued beside the supply invoice of the
    -- same period because BR-O-11 ff. forbid the two on one e-invoice; it is
    -- no invoice and carries no EN 16931 model. `bescheid_json` is the view
    -- outputd's GEBUEHRENBESCHEID kind renders, and only a Bescheid has one.
    dokumentart         TEXT        NOT NULL DEFAULT 'RECHNUNG'
                        CHECK (dokumentart IN ('RECHNUNG', 'GEBUEHRENBESCHEID')),
    bescheid_json       JSONB,
    CONSTRAINT br_bescheid_view CHECK ((dokumentart = 'GEBUEHRENBESCHEID') = (bescheid_json IS NOT NULL)),
    -- § 14 Abs. 2 Satz 2 Nr. 1 UStG: whether the Leistungsempfänger is a
    -- Unternehmer receiving for his Unternehmen, as the contract's customer
    -- segment said at billing. NULL = not recorded; the paper path refuses the
    -- § 27 Abs. 38 UStG grace on it rather than assume either answer.
    empfaenger_unternehmer BOOLEAN,
    -- The Rechnungsaussteller's tax identity (§ 14 Abs. 4 Nr. 2 UStG) the
    -- record was issued under — what selects its § 27 Abs. 38 Nr. 2 UStG
    -- Gesamtumsatz. NULL in both = not recorded, which refuses that grace.
    aussteller_ust_id      TEXT,
    aussteller_steuernummer TEXT,

    -- Monetary summary for fast reporting (avoids JSONB parse).
    --
    -- NOT NULL: every write path computes both, and a Stornorechnung is booked
    -- by negating them. A nullable column lets a correction of a record with no
    -- totals book a zero reversal against an invoice that carries an amount,
    -- and the negated JSON would still reconcile — so the constraint is what
    -- keeps the ledger and the document from disagreeing.
    total_netto_eur     NUMERIC(16, 5) NOT NULL,
    total_brutto_eur    NUMERIC(16, 5) NOT NULL,

    outcome             TEXT        NOT NULL DEFAULT 'generated' CHECK (outcome IN (
                            'generated',    -- withheld: calculated, not released
                            'dispatched',   -- issued and released for delivery
                            'paid',         -- payment confirmed
                            'partial',      -- partial payment
                            'disputed',     -- dispute raised
                            'cancelled'     -- fully reversed by a Stornorechnung
                        )),

    -- Correction invoice fields (§ 147 AO / GoBD Stornorechnung / Korrekturrechnung)
    is_correction       BOOLEAN     NOT NULL DEFAULT false,
    rating_basis        JSONB CHECK (jsonb_typeof(rating_basis) = 'object'),
    replaces_record_id  UUID UNIQUE REFERENCES billing_records(id),
    original_record_id  UUID        REFERENCES billing_records(id) ON DELETE SET NULL,
    correction_reason   TEXT,

    -- B2B Sammelrechnung / GGV bundle: NULL = standalone Einzelrechnung
    sammelrechnung_id   UUID        REFERENCES billing_records(id) ON DELETE SET NULL,

    -- ── Risk scoring (deterministic release gate) ────────────────────────────
    -- Score 0–100 from the coded findings in risk_findings; band decides the
    -- action: AUTO_RELEASED/SAMPLE dispatch immediately, REVIEW dispatches but
    -- queues for analysts until reviewed_by/-at is set via
    -- POST /api/v1/billing/{id}/reviewed, HELD blocks dispatch until
    -- released_by/-at is set via POST /api/v1/billing/{id}/release.
    risk_score        SMALLINT,
    risk_band         TEXT CHECK (risk_band IN ('AUTO_RELEASED','SAMPLE','REVIEW','HELD')),
    risk_findings     JSONB,
    released_by       TEXT,
    released_at       TIMESTAMPTZ,
    reviewed_by       TEXT,
    reviewed_at       TIMESTAMPTZ,
    -- Each stamp has its decider, and only its own band carries it.
    CONSTRAINT br_release_attributed CHECK ((released_by IS NULL) = (released_at IS NULL)),
    CONSTRAINT br_review_attributed  CHECK ((reviewed_by IS NULL) = (reviewed_at IS NULL)),
    CONSTRAINT br_review_is_review   CHECK (reviewed_at IS NULL OR risk_band = 'REVIEW'),

    -- An issued document records the template that produced it, so its
    -- appearance is reproducible for as long as the document must be kept.
    -- Templates live in outputd (content-addressed, append-only); the hash is
    -- outputd's X-Mako-Template-Hash response header, pinned here after
    -- dispatch. It crosses a service boundary, so no foreign key can guard it
    -- — outputd's append-only store policy is what keeps it resolvable.
    template_hash       TEXT,

    dispatched_at       TIMESTAMPTZ,

    -- § 40c Abs. 2 EnWG: the last day this invoice may reach the customer,
    -- from `mako_fristen::vorlauf::abrechnung_faellig`. Set on every invoice
    -- of a supply period (the run and `/calculate`); NULL on documents the
    -- paragraph does not govern (a § 41e VPP settlement, a Sammelrechnung
    -- wrapper, a GGV bundle, a Gebührenbescheid).
    due_on              DATE,

    -- Rechnung nachrechnen. `seal_sha256` is the SHA-256 over the
    -- RFC 8785 (JCS) canonical form of `rechnung_json` at issue; a verdict
    -- states whether the stored document still hashes to it. The verify token
    -- lets anyone holding the invoice recompute it without signing in; only
    -- its SHA-256 is stored, so a database read does not yield a working link.
    seal_sha256         TEXT,
    verify_token_sha256 TEXT,
    verify_revoked_at   TIMESTAMPTZ,
    -- Who revoked the token (the OIDC subject).
    verify_revoked_by   TEXT,
    CONSTRAINT br_revocation_attributed
        CHECK ((verify_revoked_at IS NULL) = (verify_revoked_by IS NULL)),

    tenant              TEXT        NOT NULL,
    created_at          TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at          TIMESTAMPTZ NOT NULL DEFAULT now()
);

CREATE UNIQUE INDEX br_verify_token ON billing_records (verify_token_sha256)
    WHERE verify_token_sha256 IS NOT NULL;

COMMENT ON TABLE billing_records IS
    '§ 14b UStG / § 147 AO / GoBD: 8-year audit ledger for all issued documents. '
    'Originals, Storno/Korrektur chains, B2B Sammelrechnungen, § 42b GGV bundles '
    'and § 41e VPP settlements.';

COMMENT ON COLUMN billing_records.rechnungsnummer IS
    '§ 14 Abs. 4 Nr. 4 UStG: einmalige Rechnungsnummer, unique per tenant.';

COMMENT ON COLUMN billing_records.is_correction IS
    'TRUE = Stornorechnung / Korrekturrechnung (rubo4e istOriginal=false). '
    'Positions are negated relative to original_record_id.';

COMMENT ON COLUMN billing_records.outcome IS
    'generated = the risk gate withheld the document; it exists but has not been '
    'released. dispatched = issued and released for delivery, whether or not an '
    'ERP webhook is configured — issuance is a property of the document, not of '
    'the operator''s integrations, and tying it to one left every invoice a '
    'permanent draft (rewritable, never template-pinned) for operators without '
    'an ERP. cancelled = fully reversed by a Stornorechnung; a cancelled period '
    'drops out of br_unique_original, so the corrected amounts can be re-billed '
    'as a fresh original — the Storno-und-Neuberechnung flow German accounting '
    'expects (with a fresh number from invoice_number_series).';

COMMENT ON COLUMN billing_records.sammelrechnung_id IS
    'FK to the consolidated document (category=SAMMEL) this per-MaLo record '
    'belongs to. NULL = standalone Einzelrechnung.';

COMMENT ON COLUMN billing_records.template_hash IS
    'The outputd template hash that rendered this invoice''s PDF. NULL until '
    'the document has been rendered, and for XML-only records.';

-- § 14 Abs. 4 Nr. 4 UStG — the number series is unique per tenant.
CREATE UNIQUE INDEX br_unique_rechnungsnummer
    ON billing_records (tenant, rechnungsnummer);

-- Subscribers book each tenant's line reference once, even after outbox retention.
CREATE TABLE billing_charge_references (
    tenant TEXT NOT NULL,
    client_reference TEXT NOT NULL,
    record_id UUID NOT NULL REFERENCES billing_records(id) ON DELETE CASCADE,
    corrects TEXT,
    PRIMARY KEY (tenant, client_reference),
    CONSTRAINT charge_distinct_original CHECK (corrects <> client_reference),
    CONSTRAINT charge_original FOREIGN KEY (tenant, corrects)
        REFERENCES billing_charge_references(tenant, client_reference)
);

-- One live original per (malo, lf, period, product, tenant).
--
-- Corrections, per-MaLo children of a bundle and cancelled periods are
-- excluded: a Storno releases the period so the corrected amounts can be
-- re-billed, and per-dispatch VPP settlements are guarded by
-- `vpp_dispatch_ledger` instead — several dispatches legitimately settle
-- within the same calendar day.
CREATE UNIQUE INDEX br_unique_original
    ON billing_records (malo_id, lf_mp_id, period_from, period_to, product_code, tenant)
    WHERE is_correction = false
      AND sammelrechnung_id IS NULL
      AND outcome <> 'cancelled'
      AND category <> 'VPP';

-- No two live originals of one MaLo, Lieferant and product cover the same
-- day. `br_unique_original` only matches an identical period, so without this
-- a Schlussrechnung could be issued over days an earlier invoice already
-- billed, and the customer would pay them twice.
CREATE EXTENSION IF NOT EXISTS btree_gist;
ALTER TABLE billing_records ADD CONSTRAINT br_no_overlapping_original
    EXCLUDE USING gist (
        tenant WITH =, malo_id WITH =, lf_mp_id WITH =, product_code WITH =,
        daterange(period_from, period_to, '[]') WITH &&
    ) WHERE (is_correction = false AND sammelrechnung_id IS NULL
             AND outcome <> 'cancelled' AND category <> 'VPP'
             AND dokumentart = 'RECHNUNG');

-- An issued document is what the customer holds: its stored form and its
-- seal never change afterwards. A draft (`generated`) may be replaced by a
-- re-run; once issued only the status, the derived columns and the verify
-- token's revocation move. The seal is written once, by the issuing
-- transaction, after the record turned `dispatched`.
CREATE OR REPLACE FUNCTION billing_records_immutable_after_issue() RETURNS trigger
    LANGUAGE plpgsql AS $$
BEGIN
    IF OLD.outcome <> 'generated' AND (
           NEW.rechnung_json IS DISTINCT FROM OLD.rechnung_json
        OR NEW.rating_basis IS DISTINCT FROM OLD.rating_basis
        OR NEW.replaces_record_id IS DISTINCT FROM OLD.replaces_record_id
        OR NEW.rated_charges IS DISTINCT FROM OLD.rated_charges
        OR (OLD.seal_sha256 IS NOT NULL AND NEW.seal_sha256 IS DISTINCT FROM OLD.seal_sha256)
        OR (OLD.verify_token_sha256 IS NOT NULL
            AND NEW.verify_token_sha256 IS DISTINCT FROM OLD.verify_token_sha256)
        OR NEW.total_netto_eur IS DISTINCT FROM OLD.total_netto_eur
        OR NEW.total_brutto_eur IS DISTINCT FROM OLD.total_brutto_eur) THEN
        RAISE EXCEPTION 'billing record % is issued; its document and seal are immutable', OLD.id
            USING ERRCODE = 'integrity_constraint_violation';
    END IF;
    RETURN NEW;
END $$;

CREATE TRIGGER billing_records_immutable_after_issue
    BEFORE UPDATE ON billing_records
    FOR EACH ROW EXECUTE FUNCTION billing_records_immutable_after_issue();

-- Period lookup per MaLo
CREATE INDEX br_malo_period   ON billing_records (malo_id, lf_mp_id, period_from DESC);
-- Outcome workflow
CREATE INDEX br_vertrag       ON billing_records (tenant, vertrags_nr) WHERE vertrags_nr IS NOT NULL;
CREATE INDEX br_outcome       ON billing_records (outcome, lf_mp_id);
-- Analyst work list: what is still undecided
CREATE INDEX br_review_queue  ON billing_records (tenant, risk_score DESC)
    WHERE risk_band IN ('REVIEW','HELD') AND released_at IS NULL AND reviewed_at IS NULL;
-- Correction chain lookup
CREATE UNIQUE INDEX br_corrections   ON billing_records (original_record_id)
    WHERE is_correction = true;
-- Sammelrechnung group
CREATE INDEX br_sammel_group  ON billing_records (sammelrechnung_id)
    WHERE sammelrechnung_id IS NOT NULL;
-- Tenant-scoped reporting
CREATE INDEX br_tenant_period ON billing_records (tenant, period_from DESC);

-- ── Unbilled periods (§ 40c Abs. 2 EnWG watch) ───────────────────────────────

-- The scheduled run and its watch share the same definition of a supply
-- original. A bundle, its children, a VPP settlement and a Gebührenbescheid
-- cannot discharge the retail supply period.
CREATE VIEW billing_supply_originals AS
    SELECT id, tenant, lf_mp_id, malo_id, period_from, period_to, outcome,
           dispatched_at, due_on
      FROM billing_records
     WHERE is_correction = false AND dokumentart = 'RECHNUNG'
       AND sammelrechnung_id IS NULL AND category NOT IN ('SAMMEL', 'VPP')
       AND due_on IS NOT NULL;

-- One refusal history per issuer and supply period.
CREATE TABLE unbilled_periods (
    tenant          TEXT        NOT NULL,
    malo_id         TEXT        NOT NULL,
    lf_mp_id        TEXT        NOT NULL,
    period_from     DATE        NOT NULL,
    period_to       DATE        NOT NULL,
    -- The period ends with the supply: it is owed an Abschlussrechnung.
    final_invoice   BOOLEAN     NOT NULL DEFAULT false,
    -- The stable refusal code (`NO_METER_DATA`, `RATE_REFUSED`,
    -- `ABSCHLAEGE_UNBEKANNT`, `STORNIERT`, …); the Desk words it from its
    -- catalogue.
    reason_code     TEXT        NOT NULL CHECK (reason_code ~ '^[A-Z][A-Z0-9_]{0,63}$'),
    due_on          DATE        NOT NULL,
    attempts        INTEGER     NOT NULL DEFAULT 1 CHECK (attempts > 0),
    first_seen_at   TIMESTAMPTZ NOT NULL DEFAULT now(),
    last_seen_at    TIMESTAMPTZ NOT NULL DEFAULT now(),
    CONSTRAINT up_period CHECK (period_from <= period_to),
    PRIMARY KEY (tenant, lf_mp_id, malo_id, period_from, period_to)
);

CREATE INDEX up_by_due ON unbilled_periods (tenant, due_on);

-- Issuance and a failed attempt may commit in either order, including when no
-- refusal exists yet. Reading the live invoice in the same database snapshot
-- keeps a delayed refusal from reopening an already issued period.
CREATE VIEW unbilled_period_status AS
    SELECT p.*, issued.id AS settled_by, issued.dispatched_at AS settled_at
      FROM unbilled_periods p
      LEFT JOIN LATERAL (
          SELECT i.id, i.dispatched_at
            FROM billing_supply_originals i
           WHERE i.tenant = p.tenant AND i.lf_mp_id = p.lf_mp_id
             AND i.malo_id = p.malo_id AND i.period_from = p.period_from
             AND i.period_to = p.period_to AND i.outcome <> 'cancelled'
             AND i.dispatched_at IS NOT NULL
           ORDER BY i.dispatched_at DESC, i.id
           LIMIT 1
      ) issued ON true;

-- A Storno takes the period's invoice back, so the period is owed one again
-- by the same date. Only an invoice that carries a § 40c date re-opens a watch.
CREATE OR REPLACE FUNCTION unbilled_periods_reopen() RETURNS trigger
    LANGUAGE plpgsql AS $$
BEGIN
    INSERT INTO unbilled_periods
        (tenant, malo_id, lf_mp_id, period_from, period_to, final_invoice,
         reason_code, due_on)
    SELECT i.tenant, i.malo_id, i.lf_mp_id, i.period_from, i.period_to,
           COALESCE(NEW.rechnung_json ->> 'rechnungstyp' = 'ABSCHLUSSRECHNUNG', false),
           'STORNIERT', i.due_on
      FROM billing_supply_originals i
     WHERE i.tenant = NEW.tenant AND i.id = NEW.id
    ON CONFLICT (tenant, lf_mp_id, malo_id, period_from, period_to) DO UPDATE
       SET reason_code = EXCLUDED.reason_code,
           final_invoice = EXCLUDED.final_invoice, due_on = EXCLUDED.due_on,
           last_seen_at = now();
    RETURN NULL;
END $$;

CREATE TRIGGER billing_records_reopen_unbilled
    AFTER UPDATE OF outcome ON billing_records
    FOR EACH ROW
    WHEN (NEW.outcome = 'cancelled' AND OLD.outcome <> 'cancelled'
          AND NEW.is_correction = false AND NEW.due_on IS NOT NULL)
    EXECUTE FUNCTION unbilled_periods_reopen();

-- ── Strom- and Energiesteuer lines ────────────────────────────────────────────

-- One typed tax line of an issued document, written by the statement that
-- writes its billing_records row. The Steueranmeldung (§ 8 StromStG, § 39
-- EnergieStG) is a sum over these, grouped by ground; a Stornorechnung carries
-- its original's lines negated, so a cancelled document nets to zero.
CREATE TABLE steuerzeilen (
    id                UUID          PRIMARY KEY DEFAULT gen_random_uuid(),
    billing_record_id UUID          NOT NULL REFERENCES billing_records(id) ON DELETE CASCADE,
    -- The line's place among its document's tax lines, from 1.
    nr                INTEGER       NOT NULL CHECK (nr > 0),
    tenant            TEXT          NOT NULL,
    steuer            TEXT          NOT NULL CHECK (steuer IN ('STROMSTEUER', 'ENERGIESTEUER')),
    art               TEXT          NOT NULL CHECK (art IN ('REGELSATZ', 'ERMAESSIGUNG', 'BEFREIUNG')),
    -- The provision the line is taxed or exempted under, as the invoice cites it.
    rechtsgrundlage   TEXT          NOT NULL,
    menge             NUMERIC(18, 6) NOT NULL,
    einheit           TEXT          NOT NULL CHECK (einheit IN ('kWh', 'kWh_Hs')),
    satz_ct           NUMERIC(12, 6) NOT NULL,
    betrag_eur        NUMERIC(16, 5) NOT NULL,
    period_from       DATE          NOT NULL,
    period_to         DATE          NOT NULL,
    created_at        TIMESTAMPTZ   NOT NULL DEFAULT now(),
    -- A tax-free quantity carries no tax.
    CONSTRAINT sz_befreiung_ohne_betrag
        CHECK (art <> 'BEFREIUNG' OR (satz_ct = 0 AND betrag_eur = 0)),
    -- Checked at the end of the statement: the upsert replacing a draft
    -- deletes the old lines and inserts the new in one statement.
    CONSTRAINT sz_unique_nr UNIQUE (billing_record_id, nr) DEFERRABLE INITIALLY IMMEDIATE
);

CREATE INDEX sz_tenant_period ON steuerzeilen (tenant, steuer, period_from);

-- ── Batch run log ─────────────────────────────────────────────────────────────

CREATE TABLE billing_run_log (
    id              UUID        PRIMARY KEY DEFAULT gen_random_uuid(),
    lf_mp_id        TEXT        NOT NULL,
    tenant          TEXT        NOT NULL,
    billing_year    SMALLINT    NOT NULL,
    billing_month   SMALLINT    NOT NULL CHECK (billing_month BETWEEN 1 AND 12),
    run_at          TIMESTAMPTZ NOT NULL DEFAULT now(),
    records_count   INTEGER     NOT NULL DEFAULT 0,
    -- Periods the sweep deliberately did not bill (a JAEHRLICH settlement it
    -- cannot supply Abschläge for). Not a fault: kept apart from errors_count
    -- so a normally configured operator does not read `failed` every month.
    skipped_count   INTEGER     NOT NULL DEFAULT 0,
    errors_count    INTEGER     NOT NULL DEFAULT 0,
    status          TEXT        NOT NULL DEFAULT 'completed'
                    CHECK (status IN ('running', 'completed', 'failed')),
    UNIQUE (tenant, lf_mp_id, billing_year, billing_month)
);

COMMENT ON TABLE billing_run_log IS
    '§40b EnWG billing-run audit: one row per (tenant, lf, calendar month), '
    'accumulated across the daily worker sweeps of that month. Per-invoice '
    'idempotency lives in billing_records (unique malo+period+product); this '
    'table answers "did the scheduled runs of month X happen, and how did '
    'they go".';

-- ── § 40b Abs. 3 EnWG — monthly Abrechnungsinformation log ────────────────────
-- Customers with remote-readable meters (iMSys) receive a free monthly
-- consumption/cost information. One row per delivered info; the UNIQUE guard
-- makes the daily worker idempotent per month.

CREATE TABLE abrechnungsinfo_log (
    id            UUID        PRIMARY KEY DEFAULT gen_random_uuid(),
    tenant        TEXT        NOT NULL,
    lf_mp_id      TEXT        NOT NULL,
    malo_id       TEXT        NOT NULL,
    info_year     SMALLINT    NOT NULL,
    info_month    SMALLINT    NOT NULL CHECK (info_month BETWEEN 1 AND 12),
    sent_at       TIMESTAMPTZ NOT NULL DEFAULT now(),
    UNIQUE (tenant, lf_mp_id, malo_id, info_year, info_month)
);

COMMENT ON TABLE abrechnungsinfo_log IS
    '§ 40b Abs. 3 EnWG: monthly Abrechnungsinformation dispatch log for '
    'iMSys/fernauslesbare MaLos. Each issuer claims a MaLo and month in the '
    'transaction that enqueues its event.';

-- ── VPP dispatch idempotency ──────────────────────────────────────────────────
-- Prevents double-billing when the outbox retries a de.mako.vpp.dispatch.confirmed
-- delivery. The §41e EnWG Aggregatorvertrag itself is Contract-context master
-- data and lives in `vertragd.aggregatorvertraege`; billingd reads it over HTTP.

CREATE TABLE vpp_dispatch_ledger (
    tx_id           TEXT        NOT NULL,
    tenant          TEXT        NOT NULL,
    -- The billing_records row generated for this dispatch, when one was.
    record_id       UUID        REFERENCES billing_records(id) ON DELETE SET NULL,
    pending_manual  BOOLEAN     NOT NULL DEFAULT FALSE CHECK (NOT pending_manual OR record_id IS NULL),
    processed_at    TIMESTAMPTZ NOT NULL DEFAULT now(),
    PRIMARY KEY (tx_id, tenant)
);

-- A transport retry and a manual settlement share a dispatch, not a delivery ID.
CREATE TABLE vpp_deliveries (
    tenant TEXT NOT NULL,
    event_source TEXT NOT NULL,
    event_id TEXT NOT NULL,
    tx_id TEXT NOT NULL,
    data_digest TEXT NOT NULL,
    PRIMARY KEY (tenant, event_source, event_id),
    FOREIGN KEY (tx_id, tenant) REFERENCES vpp_dispatch_ledger (tx_id, tenant)
);

COMMENT ON TABLE vpp_dispatch_ledger IS
    'Idempotency guard for de.mako.vpp.dispatch.confirmed webhook delivery. '
    'Prevents double-billing on outbox retry, and is the reason per-dispatch '
    'VPP settlements are exempt from br_unique_original.';

-- A source failure precedes identification of any Lieferant.
CREATE TABLE billing_discovery (
    run_id UUID NOT NULL,
    tenant TEXT NOT NULL,
    business_date DATE NOT NULL,
    started_at TIMESTAMPTZ NOT NULL DEFAULT clock_timestamp(),
    finished_at TIMESTAMPTZ,
    next_attempt_at TIMESTAMPTZ,
    origin TEXT NOT NULL CHECK (origin IN ('manual', 'scheduled')),
    PRIMARY KEY (tenant, run_id),
    ended_from DATE NOT NULL,
    ended_through DATE NOT NULL,
    status TEXT NOT NULL DEFAULT 'running',
    candidate_count BIGINT CHECK (candidate_count >= 0),
    error_code TEXT,
    CHECK (ended_through BETWEEN ended_from AND ended_from + 84),
    CHECK ((status = 'running' AND finished_at IS NULL AND error_code IS NULL AND candidate_count IS NULL)
        OR (status = 'completed' AND finished_at IS NOT NULL AND error_code IS NULL AND candidate_count IS NOT NULL)
        OR (status = 'failed' AND finished_at IS NOT NULL AND error_code IS NOT NULL AND candidate_count IS NULL))
);
CREATE INDEX billing_discovery_recent ON billing_discovery (tenant, started_at DESC, run_id);
CREATE TABLE billing_discovery_issuers (
    tenant TEXT NOT NULL,
    run_id UUID NOT NULL,
    FOREIGN KEY (tenant, run_id) REFERENCES billing_discovery(tenant, run_id),
    lf_mp_id TEXT NOT NULL,
    candidates INTEGER NOT NULL CHECK (candidates > 0),
    billed INTEGER NOT NULL CHECK (billed >= 0),
    skipped INTEGER NOT NULL CHECK (skipped >= 0),
    errors INTEGER NOT NULL CHECK (errors >= 0),
    PRIMARY KEY (tenant, run_id, lf_mp_id)
);
