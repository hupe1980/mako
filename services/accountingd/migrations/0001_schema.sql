-- ── accountingd schema — customer master data + payments satellites ──────────
--
-- The double-entry ledger itself — the journal, per-account balances, the
-- append-only Merkle log, period seals, and open-item clearing — lives in the
-- `doubleentry` crate's own schema `ledger` (see `ledger.rs`), NOT here. This
-- file holds the domain state around it: customer master data, the booking
-- drafts that feed the ledger, and the SEPA / dunning / audit machinery.
--
-- Tables:
--   accounts             — one row per (malo_id, mp_id, tenant) — Kundenstammdaten and
--                          the EEG plant accounts
--   sepa_mandates        — SEPA direct-debit mandate registry
--   dunning_cases        — Mahnwesen escalation (Mahnstufe 1–3)
--   interest_charges     — Verzugszinsen §288 BGB (default interest on overdue invoices)
--   ecb_base_rates       — Basiszinssatz history (§247 BGB)
--   payment_plans        — Zahlungsvereinbarung (structured installment agreements)
--   payment_plan_installments — individual installments per plan
--   bank_import_log      — CAMT.054 deduplication (bank transaction IDs already imported)
--   unmatched_payments   — bank lines no account claimed, until an operator assigns them
--   credit_payouts       — a Schlussrechnung's Guthaben owed back (§ 40c Abs. 3 EnWG)
--   anonymization_log    — GDPR Art. 17 erasure audit trail (INSERT-only)
--   auto_dunning_runs    — daily auto-dunning idempotency + audit
--   eeg_belege           — the EEG settlement receipts einsd announced, per receipt chain
--   eeg_payout_orders    — EEG SCT/SCT Inst payout pipeline
--   eeg_aufrechnungen    — EEG claims extinguished by Aufrechnung (§ 13 Abs. 1 Satz 2 EnFG)
--   eeg_rueckzahlungen   — what plant operators paid back of an EEG overpayment
--   sepa_collection_runs — pain.008 XML archive for audit + replay
--   jahresabschluss_runs — annual settlement idempotency
--   account_audit_log    — §238 HGB master-data change trail
--   booking_drafts       — every ledger booking, committed with its business change
--
-- Regulatory: §40 EnWG (Abschlag), §238 HGB (Buchführungspflicht), § 257 Abs. 1 Nr. 1, Abs. 4 HGB (books: 10 years),
--             §288 BGB (Verzugszinsen), GDPR Art. 15/17/20, SEPA Regulation 260/2012.
--
-- No pgcrypto: the IBAN lookup hash is computed in the application (keyed BLAKE3).
-- gen_random_uuid() is core PostgreSQL
-- (>= 13), not an extension, so surrogate keys keep their server-side default.

-- ── Kundenstammdaten ─────────────────────────────────────────────────────────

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

-- Equality over TEXT and UUID inside a GiST exclusion constraint; see
-- `dl_no_overlap`.
CREATE EXTENSION IF NOT EXISTS btree_gist;

CREATE TABLE accounts (
    account_id          UUID        PRIMARY KEY DEFAULT gen_random_uuid(),
    malo_id             TEXT        NOT NULL,
    -- The MP-ID of the own Marktrolle the account is kept under: the
    -- Lieferant's (`lf_mp_id`) for a customer, the Netzbetreiber's
    -- (`[eeg] nb_mp_id`) for an Anlagenbetreiber — the EEG payout is owed
    -- „gegen den Netzbetreiber" (§ 19 Abs. 1 EEG 2023), so it never sits on a
    -- Lieferant's Kontokorrent.
    mp_id               TEXT        NOT NULL,
    tenant              TEXT        NOT NULL,

    -- Business-partner key (Geschäftspartner) linking to vertragd.kunden.kunden_nr.
    -- One customer may hold N market-location accounts; grouping by this key gives
    -- FI-CA-style contract-account aggregation (cross-MaLo balance & dunning).
    kunden_nr           TEXT,

    -- SEPA mandate IBAN (denormalized for fast payment-matching lookup).
    -- Stored as plaintext; for encrypted deployments set iban_encrypted=true and
    -- store ciphertext here — the lookup still works via iban_hash.
    iban                TEXT,
    -- Keyed BLAKE3 hash of the normalised IBAN (uppercase, no spaces), computed in
    -- the application (see ledger/iban_hash). Used as an indexed lookup key in
    -- CAMT.054 matching even when the IBAN is encrypted. A keyed hash — not plain
    -- SHA-256 — so the small IBAN keyspace cannot be enumerated offline from it.
    iban_hash           TEXT,
    -- Set to true when `iban` column stores ciphertext.
    iban_encrypted      BOOLEAN     NOT NULL DEFAULT false,
    mandatsref          TEXT,

    -- Monthly Abschlag in EUR-cent (1 ct = 0.01 EUR)
    -- §40 Abs. 1 EnWG: Abschlag must reflect estimated consumption
    abschlag_ct         BIGINT      NOT NULL DEFAULT 0,
    -- Day of month for automated Abschlag booking (1–28)
    billing_day         SMALLINT    NOT NULL DEFAULT 1 CHECK (billing_day BETWEEN 1 AND 28),
    -- The USt rate this account's Abschlagsforderungen are raised at, as a
    -- fraction (0.19 = 19 %). § 14 Abs. 5 Satz 2 UStG: the settling invoice
    -- deducts the advances *and the tax attributable to them*, and one raised
    -- at 19 % takes a different amount of tax out of the same gross sum than
    -- one at 7 %. Copied onto each demand, so a later rate change does not
    -- rewrite what was already demanded.
    abschlag_ust_satz   NUMERIC(5,4) NOT NULL DEFAULT 0.19
                            CHECK (abschlag_ust_satz >= 0 AND abschlag_ust_satz < 1),

    -- Ledger-DERIVED balance projection (negative = credit, positive = debt),
    -- in EUR-cent. NOT the system of record: the authoritative balance is the
    -- signed net of this customer's Kontokorrent in the doubleentry ledger. This
    -- column is a materialized cache for portfolio queries (open receivables,
    -- aging, dunning candidate selection) that need set-based SUMs over all
    -- accounts. It is set ABSOLUTELY from the ledger net after every post — not
    -- incremented — so it cannot drift by arithmetic, and `reconcile_balance`
    -- re-derives it from the ledger.
    balance_ct          BIGINT      NOT NULL DEFAULT 0,

    -- The **§ 41f Abs. 3 Zahlungsverzug**, likewise ledger-derived and set
    -- absolutely. Deliberately not the same number as `balance_ct`:
    --
    --   * it counts only *open* debit residuals after FIFO clearing, so an
    --     unallocated credit cannot net an unpaid invoice out of sight;
    --   * it excludes Verzugsschaden (Mahngebühren, Verzugszinsen — see
    --     `pg::VERZUGSSCHADEN_KINDS`), which arise *because* of the default and
    --     may not count toward the threshold that authorises a disconnection;
    --   * it subtracts open `forderungs_einwaende` (§41f Abs. 3 S. 3–5).
    --
    -- Cached because deriving it walks the account's whole posting history.
    -- Refreshed on every posting, clearing and objection — the cadence of the
    -- facts it depends on, not of the questions asked about it.
    verzug_ct           BIGINT      NOT NULL DEFAULT 0,

    -- § 13 BGB — whether the customer is a Verbraucher, written from the
    -- vertragd contract by its Abrechnungskonto command. Decides the § 288
    -- Abs. 5 BGB Pauschale, which only a Schuldner who „kein Verbraucher ist"
    -- owes, and the Verzugszins: Abs. 2's nine Prozentpunkte apply „bei
    -- Rechtsgeschäften, an denen ein Verbraucher nicht beteiligt ist", Abs. 1's
    -- five otherwise. NULL = not recorded: neither the Pauschale nor the Abs. 2
    -- rate is charged on a fact nobody has established.
    verbraucher         BOOLEAN,

    -- BO4E Vorauszahlung COM: typed advance-payment schedule (§40 EnWG)
    vorauszahlung       JSONB,
    -- BO4E Zahlungsinformation COM: IBAN/BIC/Zahlungsart for SEPA batch export
    zahlungsinformation JSONB,

    -- ── Postal address (ISO 20022 PstlAdr) ───────────────────────────────────
    -- The counterparty's own address: `Cdtr/PstlAdr` when accountingd pays this
    -- account (EEG Vergütung, Jahresabschluss-Erstattung), and the fallback for
    -- `Dbtr/PstlAdr` when a mandate carries none. BO4E's Zahlungsinformation COM
    -- has no address, so it cannot come from `zahlungsinformation`.
    --
    -- Emitted in the structured ISO 20022 form, whose required elements are
    -- `town` + `country`. Nullable (no PstlAdr is emitted), refused half-filled
    -- at build time.
    -- BO4E Sparte, learned from the `de.mako.billing.rechnung.erstellt` CloudEvent.
    -- Drives the ISO 20022 `Purp/Cd` on a direct debit: `ELEC` for an
    -- electricity bill, `GASB` for gas, `WTER` for water. The code is
    -- informational — it instructs no bank — but it is what the debtor's
    -- statement and their accounting software read to categorise the
    -- collection, and an energy supplier collecting with no purpose at all is
    -- indistinguishable from any other Lastschrift on the statement.
    --
    -- Nullable: an account that has never been billed has no Sparte yet, and
    -- STROM_UND_GAS has no single ISO code, so both simply emit none.
    sparte              TEXT CHECK (sparte IS NULL OR sparte IN
                            ('STROM', 'GAS', 'FERNWAERME', 'NAHWAERME', 'WASSER', 'ABWASSER')),

    addr_town           TEXT,
    addr_country        TEXT CHECK (addr_country IS NULL OR addr_country ~ '^[A-Z]{2}$'),
    addr_street         TEXT,
    addr_building_number TEXT,
    addr_post_code      TEXT,
    addr_country_subdivision TEXT,

    -- GDPR Art. 17: set when PII was anonymized; financial records are retained
    anonymized_at       TIMESTAMPTZ,

    updated_at          TIMESTAMPTZ NOT NULL DEFAULT now(),

    -- Tenant isolation: one account per (MaLo, own MP-ID, tenant)
    UNIQUE (malo_id, mp_id, tenant),
    UNIQUE (tenant, account_id),
    CHECK (anonymized_at IS NULL OR (
        iban IS NULL AND iban_hash IS NULL AND NOT iban_encrypted AND kunden_nr IS NULL
        AND mandatsref IS NULL AND zahlungsinformation IS NULL AND vorauszahlung IS NULL
        AND addr_town IS NULL AND addr_country IS NULL AND addr_street IS NULL
        AND addr_building_number IS NULL AND addr_post_code IS NULL AND addr_country_subdivision IS NULL
    ))
);

COMMENT ON TABLE accounts IS
    'Customer master data (Kundenstammdaten) and EEG plant accounts. One row per '
    '(MaLo, own MP-ID — the Lieferant''s or the Netzbetreiber''s — tenant). '
    'balance_ct is a ledger-derived read cache, NOT the system of record — the '
    'authoritative balance is the signed net of this customer''s Kontokorrent in '
    'the doubleentry ledger. Regulatory: §40 EnWG, GDPR Art. 17.';

COMMENT ON COLUMN accounts.anonymized_at IS
    'Time of removal of customer links, payment details and addresses. Ledger entries remain.';

CREATE INDEX acct_tenant       ON accounts (tenant, mp_id);
CREATE INDEX acct_malo_tenant  ON accounts (malo_id, tenant);
CREATE INDEX acct_bp           ON accounts (tenant, kunden_nr) WHERE kunden_nr IS NOT NULL;
-- Supports the portfolio open-receivables / dunning-candidate scans.
CREATE INDEX acct_overdue      ON accounts (tenant) WHERE balance_ct > 0;
-- The §41f candidate scan: accounts actually in Verzug on the supply debt.
CREATE INDEX acct_verzug       ON accounts (tenant) WHERE verzug_ct > 0;

-- ── Abschlagsforderungen (advance-payment register) ──────────────────────────
--
-- One row per advance the operator has **demanded**. The ledger holds the money
-- fact (a Kontokorrent debit against Erhaltene Anzahlungen); this table holds
-- the two document facts it does not carry: the USt rate the advance was raised
-- at (§ 14 Abs. 5 Satz 2 UStG makes it part of the deduction), and which
-- settling invoice absorbed it, so the same advance cannot be deducted twice.
--
-- Not a second ledger. Whether an advance was **received** (§ 14 Abs. 5: „die
-- vereinnahmten Teilentgelte") is never stored here — it is the residual of
-- `entry_id` after FIFO clearing, so payment state has one home.

CREATE TABLE abschlag_forderungen (
    tenant          TEXT        NOT NULL,
    -- `ABSCHLAG-{malo}-{YYYY}-{MM}`, and also the ledger idempotency key of the
    -- debit — so a re-run of the Abschlagslauf is a no-op on both.
    reference       TEXT        NOT NULL,
    account_id      UUID        NOT NULL REFERENCES accounts (account_id) ON DELETE CASCADE,
    malo_id         TEXT        NOT NULL,
    lf_mp_id        TEXT        NOT NULL,
    -- First day of the month the advance covers.
    periode         DATE        NOT NULL,
    -- When payment is owed. The SEPA collection and the Mahnwesen both read it.
    faellig_am      DATE        NOT NULL,
    -- Gross amount demanded, in EUR-cent. Always positive: a negative advance
    -- is a Gutschrift and is booked as one.
    betrag_ct       BIGINT      NOT NULL CHECK (betrag_ct > 0),
    -- The rate contained in `betrag_ct`, copied from `accounts.abschlag_ust_satz`
    -- when the demand was raised.
    ust_satz        NUMERIC(5,4) NOT NULL CHECK (ust_satz >= 0 AND ust_satz < 1),
    -- The Kontokorrent debit. The join key for "was it paid?".
    entry_id        UUID        NOT NULL,
    -- The Rechnungsnummer of the settling invoice that deducted this advance,
    -- set when the ABSCHLAG_VERRECHNUNG for it is booked. NULL = still open
    -- towards a future Jahres-/Schlussrechnung.
    verrechnet_mit  TEXT,
    verrechnet_at   TIMESTAMPTZ,
    created_at      TIMESTAMPTZ NOT NULL DEFAULT now(),
    PRIMARY KEY (tenant, reference),
    CHECK ((verrechnet_mit IS NULL) = (verrechnet_at IS NULL))
);

COMMENT ON TABLE abschlag_forderungen IS
    'Register of demanded advance payments (Abschlagsforderungen). Carries the '
    'USt rate each advance was raised at (§ 14 Abs. 5 Satz 2 UStG) and which '
    'settling invoice absorbed it. Payment state is NOT stored here — it is the '
    'residual of entry_id in the doubleentry ledger.';

-- The billingd read path: advances of one MaLo in a period, oldest first.
CREATE INDEX af_malo_periode ON abschlag_forderungen (tenant, malo_id, lf_mp_id, periode);
-- Advances still awaiting a settling invoice.
CREATE INDEX af_offen ON abschlag_forderungen (tenant, malo_id) WHERE verrechnet_mit IS NULL;

-- ── The double-entry ledger lives in the `ledger` schema ──────────────────────
--
-- The journal is owned by the `doubleentry` crate, in its own PostgreSQL schema
-- `ledger` in this same database: an append-only Merkle log, per-account
-- balances, period seals and open-item clearing, its log refused every change
-- by triggers — see `ledger.rs`. accountingd maps each Buchungsart (RECHNUNG,
-- ZAHLUNG, EEG_GUTSCHRIFT, …) to a balanced entry there; `booking_drafts`
-- below is what a business change commits with.

-- ── SEPA direct-debit mandates ────────────────────────────────────────────────

CREATE TABLE sepa_mandates (
    mandate_id      UUID        PRIMARY KEY DEFAULT gen_random_uuid(),
    account_id      UUID        NOT NULL,
    FOREIGN KEY (tenant, account_id) REFERENCES accounts (tenant, account_id) ON DELETE CASCADE,
    tenant          TEXT        NOT NULL,
    iban            TEXT        NOT NULL,
    bic             TEXT,
    kontoinhaber    TEXT,
    -- Unique creditor-assigned Mandatsreferenz (SEPA SDD AT-01, ISO 20022
    -- Max35Text — also reused as the pain.008 EndToEndId).
    -- UNIQUE per tenant (not globally) to avoid cross-tenant namespace collisions.
    mandatsref      TEXT        NOT NULL CHECK (char_length(mandatsref) BETWEEN 1 AND 35),
    -- FRST = first collection; RCUR = recurring; FNAL = final; OOFF = one-off
    sequence_type   TEXT        NOT NULL CHECK (sequence_type IN ('FRST', 'RCUR', 'FNAL', 'OOFF')),
    signed_at       DATE        NOT NULL,
    revoked_at      DATE,
    -- ── Debtor postal address (ISO 20022 PstlAdr) ────────────────────────────
    -- Emitted in the structured form, which carries TwnNm + Ctry. Both are
    -- nullable (no PstlAdr is emitted); a *partially* filled address is refused
    -- at pain.008 build time rather than silently emitting nothing.
    debtor_town             TEXT,
    debtor_country          TEXT CHECK (debtor_country IS NULL OR debtor_country ~ '^[A-Z]{2}$'),
    debtor_street           TEXT,
    debtor_building_number  TEXT,
    debtor_post_code        TEXT,
    debtor_country_subdivision TEXT,
    -- track mandate creation date for SEPA audit trail
    created_at      TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at      TIMESTAMPTZ NOT NULL DEFAULT now(),
    -- track when the first successful collection occurred for FRST→RCUR auto-transition
    first_collected_at TIMESTAMPTZ,

    -- ── EPC dormancy (SDD Core Rulebook) ─────────────────────────────────────
    -- A mandate unused for **36 consecutive months** must be cancelled by the
    -- creditor. The clock resets on every *presentation*, including one later
    -- rejected or refunded, so this is stamped on submission rather than on
    -- settlement. The debtor banks do not enforce it; the creditor must.
    last_presented_at  TIMESTAMPTZ,

    -- ── Scheme ───────────────────────────────────────────────────────────────
    -- `CORE` (consumers; 8-week no-questions-asked refund) or `B2B` (business
    -- only; no refund right, and the debtor bank must hold the mandate).
    -- Different rulebooks and different `LclInstrm` codes, so collecting a B2B
    -- mandate as CORE grants a refund right the mandate does not carry.
    scheme          TEXT        NOT NULL DEFAULT 'CORE'
                    CHECK (scheme IN ('CORE', 'B2B'))
);

COMMENT ON COLUMN sepa_mandates.last_presented_at IS
    'EPC SDD Core Rulebook: a mandate unused for 36 consecutive months must be '
    'cancelled by the creditor. Stamped on presentation (not settlement) because '
    'the rulebook resets the clock on rejected and refunded collections too.';

-- mandatsref unique per tenant, not globally
CREATE UNIQUE INDEX sm_mandatsref_tenant ON sepa_mandates (tenant, mandatsref);

-- The Mandatsreferenz with separators stripped, for resolving an incoming
-- payment from its Verwendungszweck. A customer keys `MND-000123` back in as
-- `MND 000123`, `mnd000123`, or with the hyphen intact, and all three have to
-- find the same mandate. Generated by the database rather than the application
-- so the two spellings cannot drift, and indexed so the lookup stays a single
-- index probe instead of a sequential scan over every mandate in the tenant.
--
-- NOT unique: two distinct Mandatsreferenzen can normalise to the same string
-- (`A-1` and `A1`). `resolve_account_for_payment` refuses to book when a lookup
-- returns more than one account, which is the correct answer for that case.
ALTER TABLE sepa_mandates
    ADD COLUMN mandatsref_norm TEXT
    GENERATED ALWAYS AS (upper(regexp_replace(mandatsref, '[^A-Za-z0-9]', '', 'g'))) STORED;
CREATE INDEX sm_mandatsref_norm ON sepa_mandates (tenant, mandatsref_norm);
CREATE INDEX sm_account ON sepa_mandates (account_id);
CREATE INDEX sm_active  ON sepa_mandates (account_id)
    WHERE revoked_at IS NULL;
-- The dormancy sweep: mandates approaching or past the 36-month limit.
CREATE INDEX sm_dormant ON sepa_mandates (tenant, last_presented_at)
    WHERE revoked_at IS NULL;

-- ── Dunning cases (Mahnwesen) ─────────────────────────────────────────────────

CREATE TABLE dunning_cases (
    id              UUID        PRIMARY KEY DEFAULT gen_random_uuid(),
    account_id      UUID        NOT NULL REFERENCES accounts (account_id) ON DELETE CASCADE,
    tenant          TEXT        NOT NULL,
    stufe           SMALLINT    NOT NULL CHECK (stufe BETWEEN 1 AND 3),
    amount_due_ct   BIGINT      NOT NULL,
    issued_at       TIMESTAMPTZ NOT NULL DEFAULT now(),
    due_date        DATE        NOT NULL,
    resolved_at     TIMESTAMPTZ,
    -- ── §§41f/41g EnWG Versorgungsunterbrechung sequence ────────────────────
    sperrandrohung_at       TIMESTAMPTZ,
    sperrankuendigung_at    TIMESTAMPTZ,
    geplantes_sperrdatum    DATE,
    -- Exact makod process receipts and replayable, case-owned order intents.
    sperrauftrag_ce_id TEXT,
    entsperrauftrag_ce_id TEXT,
    suspension_request JSONB,
    restoration_request JSONB,
    stand_down_at TIMESTAMPTZ,
    cancellation_requested_at TIMESTAMPTZ,
    execution_confirmed_at TIMESTAMPTZ,
    suspension_not_executed_at TIMESTAMPTZ,
    -- The `outputd` document that communicated this Mahnung, and when. NULL
    -- means the customer has not been told: the escalation is in this table and
    -- nothing left the building — which at Mahnstufe 3 is a §§ 41f/41g sequence
    -- with no notice behind it.
    --
    -- A plain value, not a foreign key: outputd owns the document in its own
    -- database, and its append-only store keeps the reference resolvable
    -- (§ 147 AO).
    dokument_id             UUID,
    dokument_issued_at      TIMESTAMPTZ,
    CHECK ((dokument_id IS NULL) = (dokument_issued_at IS NULL)),
    -- §41g Abs. 1 S. 2 EnWG — when the Abwendungsvereinbarung offer went out. Due within one week of a demand made after the Androhung, and at
    -- the latest with the Ankündigung. Recorded separately from acceptance: a
    -- supplier that never offered and one that offered and was refused are
    -- otherwise indistinguishable.
    abwendung_angeboten_at  TIMESTAMPTZ,
    -- Phase 2 and 3 read this: the disconnection announced on `geplantes_sperrdatum`
    -- may only proceed if the announcement is still the current one.
    UNIQUE (tenant, id),
    CHECK (geplantes_sperrdatum IS NULL OR sperrankuendigung_at IS NOT NULL),
    -- No announcement, and so no Sperrauftrag, without the offer.
    CONSTRAINT ankuendigung_mit_angebot
        CHECK (sperrankuendigung_at IS NULL OR abwendung_angeboten_at IS NOT NULL)
);

COMMENT ON TABLE dunning_cases IS
    'Mahnwesen escalation (Mahnstufe 1-3). At Mahnstufe 3 a §§41f/41g EnWG '
    'disconnection sequence runs: Sperrandrohung (4 Wochen) -> Sperrankuendigung '
    '(8 Werktage) -> Sperrauftrag (ORDERS 17115) -> Entsperrauftrag (17117). '
    'What halts it lives in dunning_locks; what reduces the Verzug lives in '
    'forderungs_einwaende.';

CREATE INDEX dc_account ON dunning_cases (account_id, stufe);
-- The document sweep: open cases nobody has been told about.
CREATE INDEX dc_undocumented ON dunning_cases (tenant, issued_at)
    WHERE resolved_at IS NULL AND dokument_id IS NULL;
CREATE INDEX dc_overdue ON dunning_cases (tenant, due_date)
    WHERE resolved_at IS NULL;
-- §41f Abs. 7 candidate scan: disconnected cases awaiting restoration.
-- Delivery evidence for the exact notice requested from the supplier's letter service.
CREATE TABLE dunning_notices (
    notice_id UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    tenant TEXT NOT NULL,
    case_id UUID NOT NULL,
    kind TEXT NOT NULL CHECK (kind IN ('warning', 'announcement')),
    queued_at TIMESTAMPTZ NOT NULL,
    delivered_at TIMESTAMPTZ,
    channel TEXT CHECK (channel IN ('post', 'electronic')),
    receipt TEXT,
    FOREIGN KEY (tenant, case_id) REFERENCES dunning_cases(tenant, id) ON DELETE CASCADE,
    UNIQUE (case_id, kind, queued_at),
    UNIQUE (tenant, receipt),
    CHECK ((delivered_at IS NULL) = (receipt IS NULL)),
    CHECK ((delivered_at IS NULL) = (channel IS NULL)),
    CHECK (delivered_at >= queued_at),
    CHECK (receipt IS NULL OR length(btrim(receipt)) BETWEEN 1 AND 256),
    CHECK (kind <> 'announcement' OR channel = 'post')
);

CREATE TABLE suspension_approvals (
    tenant TEXT NOT NULL,
    case_id UUID NOT NULL,
    notice_id UUID NOT NULL REFERENCES dunning_notices(notice_id) ON DELETE CASCADE,
    reviewer TEXT NOT NULL CHECK (btrim(reviewer) <> ''),
    malo_id TEXT NOT NULL,
    lf_mp_id TEXT NOT NULL,
    planned DATE NOT NULL,
    amount_due_ct BIGINT NOT NULL CHECK (amount_due_ct > 0),
    approved_at TIMESTAMPTZ NOT NULL DEFAULT clock_timestamp(),
    FOREIGN KEY (tenant, case_id) REFERENCES dunning_cases(tenant, id) ON DELETE CASCADE,
    PRIMARY KEY (tenant, case_id, notice_id, reviewer, malo_id, lf_mp_id, planned, amount_due_ct)
);

CREATE INDEX dc_entsperr ON dunning_cases (tenant)
    WHERE sperrauftrag_ce_id IS NOT NULL AND entsperrauftrag_ce_id IS NULL;

-- CloudEvent idempotency needs no table here: the ledger post is keyed by the
-- CloudEvent id, so a redelivery replays as a store-level no-op.

-- ── Mahnsperren (dunning locks) ───────────────────────────────────────────────
--
-- A reason to stop dunning an account, with a validity period and an audit
-- trail. The shape is FI-CA's dunning lock: a reason code, a scope, a validity.
-- § 41f Abs. 2 makes the Schutzbeduerftigkeit 'auf Verlangen glaubhaft zu
-- machen', i.e. reviewable, so a flag that can only ever be set is the wrong
-- shape for a halt.
--
-- **Account-scoped**: disconnection is per supply point, and auto-dunning opens
-- a fresh case per Mahnstufe.

CREATE TABLE dunning_locks (
    lock_id         UUID        PRIMARY KEY DEFAULT gen_random_uuid(),
    tenant          TEXT        NOT NULL,
    account_id      UUID        NOT NULL REFERENCES accounts (account_id) ON DELETE CASCADE,

    grund           TEXT        NOT NULL CHECK (grund IN (
                        -- §41g Abs. 1 S. 10 — accepted in Textform before the
                        -- disconnection was carried out; bars it outright.
                        'abwendungsvereinbarung',
                        -- §41f Abs. 2 — konkrete Gefahr fuer Leib oder Leben by
                        -- reason of personal or health circumstances.
                        'schutzbeduerftigkeit',
                        -- §41f Abs. 1 S. 2 — the customer showed hinreichende
                        -- Aussicht that they will meet their obligations.
                        'zahlungsaussicht',
                        -- § 87 InsO — the debtor is in Insolvenz: „Die
                        -- Insolvenzgläubiger können ihre Forderungen nur nach
                        -- den Vorschriften über das Insolvenzverfahren
                        -- verfolgen." Automatic dunning opens and escalates no
                        -- Mahnstufe on the account while it is live.
                        'insolvenz',
                        -- Anything else an operator decides, always with a note.
                        'operator')),
    -- The citation the lock rests on, e.g. '§41g Abs. 1 S. 10 EnWG'. Free text
    -- rather than an enum: the same ground can rest on different Saetze.
    rechtsgrundlage TEXT        NOT NULL,
    note            TEXT,
    CHECK (grund <> 'operator' OR note IS NOT NULL),

    valid_from      DATE        NOT NULL DEFAULT heute(),
    -- NULL = open-ended. Permitted (a Schutzbeduerftigkeit may have no
    -- foreseeable end) but surfaced for review, so it stays a decision.
    valid_to        DATE,
    CHECK (valid_to IS NULL OR valid_to >= valid_from),

    -- Lifting is an act with its own reason, not a column set back to NULL.
    -- `vereinbarung_gebrochen` is §41g Abs. 1 S. 11: the sequence may resume, but
    -- §41f Abs. 1 S. 2 and Abs. 5 must be re-observed, so lifting for that reason
    -- also clears the Ankuendigung state on the account's open cases.
    aufgehoben_at    TIMESTAMPTZ,
    aufhebung_grund  TEXT,
    CHECK ((aufgehoben_at IS NULL) = (aufhebung_grund IS NULL)),

    -- `sub` of the operator who set it (§238 HGB traceability).
    created_by      TEXT,
    created_at      TIMESTAMPTZ NOT NULL DEFAULT now()
);

COMMENT ON TABLE dunning_locks IS
    'Reasons to stop dunning an account (FI-CA Mahnsperre): §41g Abs. 1 S. 10 '
    'Abwendungsvereinbarung, §41f Abs. 2 Schutzbeduerftigkeit, §41f Abs. 1 S. 2 '
    'Zahlungsaussicht, or an operator decision. Account-scoped, dated, and lifted '
    'with a reason.';

-- The hot path: "is this account locked today?".
CREATE INDEX dl_active ON dunning_locks (account_id, valid_from, valid_to)
    WHERE aufgehoben_at IS NULL;
CREATE INDEX dl_tenant ON dunning_locks (tenant, created_at DESC);
-- Open-ended locks that nobody has revisited.
CREATE INDEX dl_review ON dunning_locks (tenant, valid_from)
    WHERE aufgehoben_at IS NULL AND valid_to IS NULL;

-- One live lock per ground per account. Lifting is by `lock_id`, so a second
-- live lock on the same ground makes lifting the first do nothing an operator
-- can see: dunning stays halted with the record saying it was released.
--
-- Scoped to the ground, because different grounds legitimately run at once — a
-- Schutzbeduerftigkeit under § 41f Abs. 2 does not displace an accepted
-- Abwendungsvereinbarung under § 41g Abs. 1 S. 10, and each is lifted on its own
-- facts. `valid_to` is inclusive, as every reader of this table treats it.
ALTER TABLE dunning_locks
    ADD CONSTRAINT dl_no_overlap EXCLUDE USING gist (
        tenant     WITH =,
        account_id WITH =,
        grund      WITH =,
        daterange(valid_from, valid_to, '[]') WITH &&
    ) WHERE (aufgehoben_at IS NULL);

-- ── Forderungseinwände (§ 41f Abs. 3 S. 3–5 EnWG) ────────────────────────────
--
-- Amounts that must stay **out of the Verzug calculation** when deciding whether
-- a disconnection is permitted. Not locks: they do not halt the sequence, they
-- reduce the number it is measured against, and the sequence stops by itself
-- when what is left falls below the Abs. 3 gates. The list is the statute's.

CREATE TABLE forderungs_einwaende (
    einwand_id      UUID        PRIMARY KEY DEFAULT gen_random_uuid(),
    tenant          TEXT        NOT NULL,
    account_id      UUID        NOT NULL REFERENCES accounts (account_id) ON DELETE CASCADE,
    -- The disputed booking, where one can be pointed at. NULL when the objection
    -- is against a part of the account rather than one document.
    ledger_entry_id UUID,

    art             TEXT        NOT NULL CHECK (art IN (
                        -- S. 3 — form- und fristgerecht, schluessig bestritten,
                        -- and not titled. Whether it qualifies is a human call;
                        -- recording it is the operator's act.
                        'forderung_bestritten',
                        -- S. 4 — a disputed price increase.
                        'preiserhoehung_bestritten',
                        -- S. 5 — the claim is before a §111b EnWG Schlichtung.
                        'schlichtung',
                        -- S. 3 — instalments under an agreement, not yet due.
                        'ratenzahlung_nicht_faellig')),
    betrag_ct       BIGINT      NOT NULL CHECK (betrag_ct > 0),
    erhoben_am      DATE        NOT NULL DEFAULT heute(),
    note            TEXT,

    -- Resolved: upheld, withdrawn, or decided against the customer. Either way
    -- the amount re-enters the Verzug from that point.
    erledigt_at     TIMESTAMPTZ,
    erledigung      TEXT        CHECK (erledigung IN
                        ('stattgegeben', 'zurueckgenommen', 'zurueckgewiesen')),
    CHECK ((erledigt_at IS NULL) = (erledigung IS NULL)),

    created_by      TEXT,
    created_at      TIMESTAMPTZ NOT NULL DEFAULT now()
);

COMMENT ON TABLE forderungs_einwaende IS
    'Amounts excluded from the § 41f Abs. 3 Zahlungsverzug: bestrittene '
    'Forderungen und Preiserhoehungen, §111b Schlichtungsverfahren, and '
    'noch nicht faellige Ratenzahlungsrueckstaende. They reduce the arrears the '
    'disconnection threshold is measured against; they do not halt the sequence.';

CREATE INDEX fe_open   ON forderungs_einwaende (account_id)
    WHERE erledigt_at IS NULL;
CREATE INDEX fe_tenant ON forderungs_einwaende (tenant, erhoben_am DESC);

-- ── GDPR Art. 17 anonymization log (INSERT-only) ──────────────────────────────

CREATE TABLE anonymization_log (
    id                  UUID        PRIMARY KEY DEFAULT gen_random_uuid(),
    account_id          UUID        NOT NULL,
    tenant              TEXT        NOT NULL,
    malo_id             TEXT        NOT NULL,
    requested_by        TEXT        NOT NULL,
    legal_basis         TEXT        NOT NULL,
    -- JSON array of anonymized column names
    anonymized_fields   JSONB       NOT NULL DEFAULT '[]',
    anonymized_at       TIMESTAMPTZ NOT NULL DEFAULT now()
    -- No updated_at — this table is INSERT-only (immutable audit log)
);

COMMENT ON TABLE anonymization_log IS
    'GDPR Art. 17 erasure audit trail (INSERT-only). '
    'Proves compliance per GDPR Art. 5(2) accountability principle.';

CREATE UNIQUE INDEX anon_log_account ON anonymization_log (tenant, account_id);
CREATE INDEX anon_log_tenant  ON anonymization_log (tenant, anonymized_at DESC);

-- ── Auto-dunning run log ──────────────────────────────────────────────────────

CREATE TABLE auto_dunning_runs (
    id                  UUID        PRIMARY KEY DEFAULT gen_random_uuid(),
    tenant              TEXT        NOT NULL,
    run_date            DATE        NOT NULL,
    accounts_checked    INTEGER     NOT NULL DEFAULT 0,
    dunning_created     INTEGER     NOT NULL DEFAULT 0,
    dunning_escalated   INTEGER     NOT NULL DEFAULT 0,
    run_at              TIMESTAMPTZ NOT NULL DEFAULT now(),
    -- One run per (tenant, day) — prevents double-dunning from worker restarts
    UNIQUE (tenant, run_date)
);

COMMENT ON TABLE auto_dunning_runs IS
    'Idempotency guard and audit trail for automatic Mahnwesen escalation. '
    'One row per (tenant, calendar day) — prevents double-dunning on restart.';

-- ── EEG settlement receipts (einsd) ──────────────────────────────────────────
--
-- One row per `de.mako.eeg.verguetung.berechnet` / `de.mako.eeg.marktpraemie.berechnet`
-- CloudEvent. A settlement period — plant (`tr_id`), billing year and month —
-- is one **receipt chain**: einsd's initial receipt and every § 147 AO
-- correction after it each state the *whole* amount owed for the period
-- (`anspruch_ct`), so the chain's current receipt is the one einsd wrote last
-- (`ketten_folge`, the position einsd assigns in the write that records the
-- receipt), whatever order the events arrive in and whatever any clock says.
--
-- `gutschrift_delta_ct` is what the receipt changed the period's claim by, and
-- is what its ledger entry books: the initial receipt books its amount, a
-- correction the difference, a receipt overtaken by a later one nothing.
-- Booking a correction's whole amount would credit the period twice.
CREATE TABLE eeg_belege (
    tenant              TEXT        NOT NULL,
    source_ce_id        TEXT        NOT NULL,
    konto_pays           BOOLEAN     NOT NULL,
    receipt_digest      BYTEA       NOT NULL CHECK (octet_length(receipt_digest) = 32),
    art                 TEXT        NOT NULL CHECK (art IN ('VERGUETUNG', 'MARKTPRAEMIE')),
    receipt_id          UUID        NOT NULL,
    -- The einsd receipt this one corrects; NULL for an initial receipt.
    korrektur_von       UUID,
    tr_id               TEXT        NOT NULL,
    malo_id             TEXT        NOT NULL,
    account_id          UUID        NOT NULL,
    FOREIGN KEY (tenant, account_id) REFERENCES accounts (tenant, account_id) ON DELETE CASCADE,
    billing_year        SMALLINT    NOT NULL,
    billing_month       SMALLINT    NOT NULL CHECK (billing_month BETWEEN 1 AND 12),
    -- The receipt's settlement in EUR-cent, rounded kaufmännisch (DIN 1333).
    -- Negative when the period nets to a claim on the plant operator.
    anspruch_ct         BIGINT      NOT NULL,
    gutschrift_delta_ct BIGINT      NOT NULL,
    vat_ct              BIGINT      NOT NULL,
    vat_delta_ct        BIGINT      NOT NULL,
    ketten_folge        BIGINT      NOT NULL CHECK (ketten_folge > 0),
    -- Creditor as einsd forwarded it; NULL → the account's zahlungsinformation.
    bank_iban           TEXT,
    zahlungsempfaenger  TEXT,
    -- The creditor's postal address (`zahlungsempfaenger_anschrift`, ISO 20022
    -- `PstlAdr`) as the receipt stated it; all NULL → the account's `addr_*`.
    creditor_town             TEXT,
    creditor_country          TEXT CHECK (creditor_country IS NULL OR creditor_country ~ '^[A-Z]{2}$'),
    creditor_street           TEXT,
    creditor_building_number  TEXT,
    creditor_post_code        TEXT,
    creditor_country_subdivision TEXT,
    received_at         TIMESTAMPTZ NOT NULL DEFAULT now(),
    PRIMARY KEY (tenant, source_ce_id)
);

-- One receipt per chain position: a second event claiming a position already
-- taken is not a receipt einsd wrote.
CREATE UNIQUE INDEX eeg_belege_kette ON eeg_belege (tenant, tr_id, billing_year, billing_month, ketten_folge);
-- An account a receipt was booked to is an EEG plant account
-- (`accountingd::pg::is_eeg_anlagenkonto`): never an Offener Posten, never
-- dunned, never in the §§ 41f/41g sequence.
CREATE INDEX eeg_belege_account ON eeg_belege (tenant, account_id);

-- ── EEG Einspeisevergütung payout orders (§25 EEG 2023) ─────────────────────
--
-- A payout order pays a receipt chain's **outstanding difference**: the current
-- receipt's `anspruch_ct` less what was already paid or ordered for the chain
-- (every order not `RJCT`/`CANC`, plus every Aufrechnung, less every
-- Rückzahlung the operator made). A correction is
-- therefore paid as the difference, never as its whole amount again; a
-- rejected order is no longer counted, so the next run pays the chain again.
-- The row tracks the lifecycle from pain.001 generation → bank submission →
-- pain.002 confirmation.
--
-- Two payment types:
--   SCT_INST — SEPA Credit Transfer Instant (pain.001.001.09)
--              Settles in <10 seconds (EU 2024/886 mandatory from Oct 2025).
--              Preferred for monthly EEG payouts where plant operators rely on
--              immediate liquidity (§25 Abs. 1 EEG 2023: "unverzüglich").
--   SCT_CORE — Standard SEPA Credit Transfer (pain.001.003.03)
--              D+1 settlement. Fallback when bank does not support SCT Inst.
--
-- `end_to_end_ref` carries the ISO 20022 EndToEndId used in the pain.001 XML.
-- It is constructed as: EEG-{malo_id_short}-{year}-{month}-{payout_id_short}
-- Unique per payout order; used to correlate pain.002 status reports.
--
-- `pain001_xml` stores the generated XML verbatim for bank audit and replay.
-- `pain002_status` carries the ISO 20022 status the bank reported, verbatim:
--   ACTC accepted technical validation · ACCP accepted customer profile
--   ACSP accepted, in clearing        · ACSC settlement completed (funds moved)
--   ACWC accepted with change         · PART partially accepted
--   PDNG pending                      · RJCT rejected (see pain002_reason)
--   CANC cancelled before submission (accountingd's own, not an ISO code)
-- ACSC is the only status that means the money has actually moved; `settled_at`
-- is stamped on the first accepted status and is a submission milestone, not a
-- settlement proof.
--
-- Verification of Payee (mandatory for euro credit transfers since 2025-10-09)
-- reports on a *different axis* and is stored separately in `vop_outcome`: RCVC
-- says a payee name matched, which is not a statement about acceptance.

CREATE TABLE eeg_payout_orders (
    payout_id       UUID        PRIMARY KEY DEFAULT gen_random_uuid(),
    malo_id         TEXT        NOT NULL,
    account_id      UUID        NOT NULL REFERENCES accounts(account_id) ON DELETE CASCADE,
    -- The plant and billing month of the receipt chain the order pays — NOT
    -- NULL, because an order without them is one the EnFG ledger cannot
    -- attribute to a plant, a month or a head.
    tr_id           TEXT        NOT NULL,
    billing_year    SMALLINT    NOT NULL,
    billing_month   SMALLINT    NOT NULL CHECK (billing_month BETWEEN 1 AND 12),
    -- Amount in EUR-cent (positive = payout to plant operator)
    amount_ct       BIGINT      NOT NULL CHECK (amount_ct > 0),
    creditor_iban   TEXT        NOT NULL,
    creditor_name   TEXT        NOT NULL,
    -- Creditor postal address (ISO 20022 PstlAdr) — see the note on
    -- `sepa_mandates.debtor_*`.
    creditor_town             TEXT,
    creditor_country          TEXT CHECK (creditor_country IS NULL OR creditor_country ~ '^[A-Z]{2}$'),
    creditor_street           TEXT,
    creditor_building_number  TEXT,
    creditor_post_code        TEXT,
    creditor_country_subdivision TEXT,
    -- SCT_INST or SCT_CORE
    payment_type    TEXT        NOT NULL CHECK (payment_type IN ('SCT_INST', 'SCT_CORE')),
    -- ISO 20022 EndToEndId — unique per order, correlates pain.001 + pain.002
    end_to_end_ref  TEXT        NOT NULL,
    -- Verbatim pain.001 XML (for audit, bank replay, and debugging)
    pain001_xml     TEXT,
    -- ISO 20022 payment status reported by the bank (see the note above).
    pain002_status  TEXT        CHECK (pain002_status IN
                        ('ACTC','ACCP','ACSP','ACSC','ACWC','PART','PDNG','RJCT','CANC')),
    -- EPC SEPA reason code from pain.002 (e.g. AC01 = invalid IBAN, AM04 = insufficient funds)
    pain002_reason  TEXT,
    -- Verification of Payee outcome, a separate axis from acceptance:
    --   MATCH · CLOSE_MATCH · NO_MATCH · NOT_APPLICABLE
    -- On CLOSE_MATCH the payee's actual name, as the payee's PSP holds it,
    -- arrives in the pain.002 AddtlInf and is kept in `vop_name` so an operator
    -- can compare it before releasing the payment.
    vop_outcome     TEXT        CHECK (vop_outcome IN
                        ('MATCH','CLOSE_MATCH','NO_MATCH','NOT_APPLICABLE')),
    vop_name        TEXT,
    vop_reported_at TIMESTAMPTZ,
    -- When pain.001 XML was submitted to the bank adapter
    submitted_at    TIMESTAMPTZ,
    -- When ACCP confirmation was received (funds credited to plant operator)
    settled_at      TIMESTAMPTZ,
    -- The CloudEvent of the chain's current receipt when the order was made.
    source_ce_id    TEXT        NOT NULL,
    tenant          TEXT        NOT NULL,
    created_at      TIMESTAMPTZ NOT NULL DEFAULT now()
);

COMMENT ON TABLE eeg_payout_orders IS
    'EEG Einspeisevergütung SEPA Credit Transfer orders. '
    'Each order pays a receipt chain''s outstanding difference. Full pain.001 XML + pain.002 lifecycle. '
    'Regulatory: §25 Abs. 1 EEG 2023 (unverzüglich), EU Reg 2024/886 (SCT Inst).';

-- Idempotency is the chain difference, computed under a per-chain advisory
-- lock: a replayed receipt finds nothing outstanding.
CREATE INDEX eeg_payout_kette ON eeg_payout_orders (tenant, tr_id, billing_year, billing_month);
-- Unique on EndToEndId (ISO 20022 requirement)
CREATE UNIQUE INDEX eeg_payout_e2e         ON eeg_payout_orders (end_to_end_ref);
-- Fast status monitoring (bank integration health dashboard)
CREATE INDEX eeg_payout_status    ON eeg_payout_orders (tenant, payment_type, pain002_status);
CREATE INDEX eeg_payout_malo      ON eeg_payout_orders (malo_id, billing_year, billing_month, tenant);
-- Pending orders awaiting pain.002 confirmation (retry worker)
CREATE INDEX eeg_payout_pending   ON eeg_payout_orders (tenant, created_at)
    WHERE pain002_status IS NULL OR pain002_status = 'PDNG';

-- ── EEG Aufrechnungen (§ 13 Abs. 1 Satz 2 EnFG) ─────────────────────────────
--
-- A plant operator's EEG claim the Netzbetreiber extinguished by Aufrechnung
-- instead of paying it. „Als geleistete Zahlungen im Sinn des Satzes 1 gelten
-- auch Forderungen eines Anlagenbetreibers auf Zahlung, die durch Aufrechnung
-- erloschen sind" (§ 13 Abs. 1 Satz 2 EnFG), so the ÜNB reimburses it like a
-- settled payout; `GET /api/v1/eeg/enfg-zahlungen` serves both.
--
-- `gegenforderung` is the claim it was set off against, one per admissible
-- set-off in the EEG 2023: EEG_52_PFLICHTZAHLUNG (§ 52 Abs. 6 Satz 2),
-- ENFG_UMLAGE (§ 27 Abs. 1 Satz 2), UNBESTRITTEN (§ 27 Abs. 1 Satz 1 — only a
-- claim „unbestritten oder rechtskräftig festgestellt"). A § 52 set-off is also
-- the Netzbetreiber's § 52 income, which § 14 Satz 1 Nr. 3 EnFG makes owed to
-- the ÜNB.
CREATE TABLE eeg_aufrechnungen (
    aufrechnung_id  UUID        PRIMARY KEY DEFAULT gen_random_uuid(),
    tenant          TEXT        NOT NULL,
    tr_id           TEXT        NOT NULL,
    malo_id         TEXT        NOT NULL,
    billing_year    SMALLINT    NOT NULL,
    billing_month   SMALLINT    NOT NULL CHECK (billing_month BETWEEN 1 AND 12),
    amount_ct       BIGINT      NOT NULL CHECK (amount_ct > 0),
    gegenforderung  TEXT        NOT NULL CHECK (gegenforderung IN
                        ('EEG_52_PFLICHTZAHLUNG', 'ENFG_UMLAGE', 'UNBESTRITTEN')),
    erklaert_am     DATE        NOT NULL,
    vermerk         TEXT,
    erfasst_von     TEXT,
    created_at      TIMESTAMPTZ NOT NULL DEFAULT now(),
    -- One declaration per plant, month, Gegenforderung and day: a resent
    -- request is a conflict, not a second set-off of the same claim.
    UNIQUE (tenant, tr_id, billing_year, billing_month, gegenforderung, erklaert_am)
);

CREATE INDEX eeg_aufrechnungen_month ON eeg_aufrechnungen (tenant, billing_year, billing_month);

-- ── EEG Rückzahlungen ────────────────────────────────────────────────────────
--
-- What a plant operator paid back of a receipt chain's overpayment — a chain
-- whose current receipt is below what was already paid for it
-- (`GET /api/v1/eeg/rueckforderungen`). Each is booked `EEG_RUECKZAHLUNG` on
-- the plant's Kontokorrent and counted against the chain in `eeg_ketten`, so a
-- repaid chain leaves the list. Never more than is owed back
-- (`accountingd::eeg_auszahlung::erfasse_rueckzahlung`).
CREATE TABLE eeg_rueckzahlungen (
    rueckzahlung_id UUID        PRIMARY KEY DEFAULT gen_random_uuid(),
    tenant          TEXT        NOT NULL,
    tr_id           TEXT        NOT NULL,
    malo_id         TEXT        NOT NULL,
    billing_year    SMALLINT    NOT NULL,
    billing_month   SMALLINT    NOT NULL CHECK (billing_month BETWEEN 1 AND 12),
    amount_ct       BIGINT      NOT NULL CHECK (amount_ct > 0),
    eingegangen_am  DATE        NOT NULL,
    vermerk         TEXT,
    erfasst_von     TEXT,
    created_at      TIMESTAMPTZ NOT NULL DEFAULT now(),
    -- One repayment per chain and day: a resent request is a conflict, not a
    -- second repayment of the same claim.
    UNIQUE (tenant, tr_id, billing_year, billing_month, eingegangen_am)
);

-- ── EEG receipt chains ───────────────────────────────────────────────────────
--
-- Each settlement period's current receipt beside what was paid or ordered for
-- it. `geleistet_ct` counts every payout order the bank has not rejected or
-- that was not cancelled, and every Aufrechnung (§ 13 Abs. 1 Satz 2 EnFG counts
-- a claim extinguished by set-off as paid), less every Rückzahlung. What the
-- chain still earns, or what the plant operator owes back, is
-- `anspruch_ct − geleistet_ct` (`accountingd::eeg_auszahlung::ausgleich`).
CREATE VIEW eeg_ketten AS
SELECT b.tenant, b.tr_id, b.billing_year, b.billing_month, b.malo_id, b.account_id,
       b.art, b.receipt_id, b.source_ce_id, b.anspruch_ct, b.ketten_folge, b.konto_pays,
       b.bank_iban, b.zahlungsempfaenger,
       b.creditor_town, b.creditor_country, b.creditor_street, b.creditor_building_number,
       b.creditor_post_code, b.creditor_country_subdivision,
       (COALESCE((SELECT sum(o.amount_ct) FROM eeg_payout_orders o
                   WHERE o.tenant = b.tenant AND o.tr_id = b.tr_id
                     AND o.billing_year = b.billing_year AND o.billing_month = b.billing_month
                     AND o.pain002_status IS DISTINCT FROM 'RJCT'
                     AND o.pain002_status IS DISTINCT FROM 'CANC'), 0)
      + COALESCE((SELECT sum(a.amount_ct) FROM eeg_aufrechnungen a
                   WHERE a.tenant = b.tenant AND a.tr_id = b.tr_id
                     AND a.billing_year = b.billing_year AND a.billing_month = b.billing_month), 0)
      - COALESCE((SELECT sum(r.amount_ct) FROM eeg_rueckzahlungen r
                   WHERE r.tenant = b.tenant AND r.tr_id = b.tr_id
                     AND r.billing_year = b.billing_year AND r.billing_month = b.billing_month), 0)
       )::bigint AS geleistet_ct
  FROM (SELECT DISTINCT ON (tenant, tr_id, billing_year, billing_month) *
          FROM eeg_belege
         ORDER BY tenant, tr_id, billing_year, billing_month, ketten_folge DESC) b;

-- ── SEPA pain.008 collection runs (persist for audit + replay) ─────────
--
-- Every pain.008 batch is stored here.  Provides full audit trail per SEPA
-- Rulebook DS-01 requirements and allows replay if the ERP webhook fails.
-- One row per scheduled batch (one per billing_day per day).

CREATE TABLE sepa_collection_runs (
    run_id          UUID        PRIMARY KEY DEFAULT gen_random_uuid(),
    tenant          TEXT        NOT NULL,
    -- Date the pain.008 batch targets (collection date at debtor bank)
    collection_date DATE        NOT NULL,
    -- GrpHdr/MsgId of the submitted message — the key a pain.002 reply quotes in
    -- OrgnlMsgId and a pain.007 reversal must reference in its own GrpHdr.
    msg_id          TEXT        NOT NULL,
    -- Verbatim pain.008 XML (for audit, ERP replay, bank resubmission)
    pain008_xml     TEXT        NOT NULL,
    -- Total amount in ct across all entries
    total_ct        BIGINT      NOT NULL,
    mandate_count   INTEGER     NOT NULL DEFAULT 0,
    -- Status of ERP webhook delivery
    -- PENDING = generated, not yet confirmed by ERP
    -- DISPATCHED = ERP acknowledged
    -- FAILED = ERP webhook error (manual retry required)
    dispatch_status TEXT        NOT NULL DEFAULT 'PENDING'
                    CHECK (dispatch_status IN ('PENDING', 'DISPATCHED', 'FAILED')),
    dispatched_at   TIMESTAMPTZ,
    created_at      TIMESTAMPTZ NOT NULL DEFAULT now()
);

COMMENT ON TABLE sepa_collection_runs IS
    'SEPA SDD pain.008 batch archive. One row per scheduled collection run. '
    'Pain.008 XML persisted for regulatory audit (SEPA Rulebook DS-01) and ERP replay.';

-- Prevent duplicate batches for the same collection date per tenant
CREATE UNIQUE INDEX scr_tenant_date ON sepa_collection_runs (tenant, collection_date);
CREATE INDEX scr_tenant_status ON sepa_collection_runs (tenant, dispatch_status, created_at);
-- A pain.002 reply quotes OrgnlMsgId; a camt Btch block quotes MsgId + PmtInfId.
CREATE UNIQUE INDEX scr_msg_id ON sepa_collection_runs (tenant, msg_id);

-- ── What each collection run actually collected ──────────────────────────────
--
-- The run row stores the XML; this table stores what is *in* it, one row per
-- collected mandate. Without it a bank reply cannot be attributed: a pain.002
-- rejection names an EndToEndId, a camt booking names a PmtInfId in its `Btch`
-- block, and a pain.007 reversal has to restate the original amount, mandate
-- and collection date exactly as submitted. Re-parsing the archived XML for
-- each of those would make the file the system of record.
--
-- No IBAN or account holder is duplicated here: both live on `sepa_mandates`
-- and are reached through `mandate_id`, so GDPR Art. 17 erasure keeps working
-- from one place. A reversal for an erased mandate is correctly impossible.

CREATE TABLE sepa_collection_entries (
    entry_id        UUID        PRIMARY KEY DEFAULT gen_random_uuid(),
    run_id          UUID        NOT NULL REFERENCES sepa_collection_runs (run_id) ON DELETE CASCADE,
    tenant          TEXT        NOT NULL,
    -- NULL once the mandate is deleted; the audit row survives it.
    mandate_id      UUID        REFERENCES sepa_mandates (mandate_id) ON DELETE SET NULL,
    account_id      UUID        REFERENCES accounts (account_id) ON DELETE SET NULL,
    -- Mandatsreferenz (AT-01) — accountingd also uses it as the EndToEndId.
    mandatsref      TEXT        NOT NULL,
    end_to_end_id   TEXT        NOT NULL,
    -- PmtInfId of the group this entry sat in (`<MsgId>-<SEQ>`).
    payment_info_id TEXT        NOT NULL,
    sequence_type   TEXT        NOT NULL CHECK (sequence_type IN ('FRST', 'RCUR', 'FNAL', 'OOFF')),
    -- The scheme this collection went out under. Recorded on the entry rather
    -- than looked up from the mandate later, because a pain.007 reversal must
    -- restate the original **as submitted** — and the mandate may have been
    -- migrated between schemes since.
    scheme          TEXT        NOT NULL DEFAULT 'CORE' CHECK (scheme IN ('CORE', 'B2B')),
    amount_ct       BIGINT      NOT NULL CHECK (amount_ct > 0),
    -- Lifecycle, driven by the bank's own replies:
    --   SUBMITTED  written when the pain.008 is generated
    --   SETTLED    an accepted pain.002 status, or a matching camt booking
    --   REJECTED   pain.002 RJCT (never left the bank)
    --   RETURNED   camt.054 Rückläufer after settlement (R-transaction)
    --   REVERSED   the creditor sent it back via pain.007
    --   RECALLED   a camt.055 was accepted before it settled (camt.029 `ACCR`)
    status          TEXT        NOT NULL DEFAULT 'SUBMITTED'
                    CHECK (status IN (
                        'SUBMITTED', 'SETTLED', 'REJECTED', 'RETURNED', 'REVERSED', 'RECALLED'
                    )),
    status_reason   TEXT,
    status_at       TIMESTAMPTZ,
    created_at      TIMESTAMPTZ NOT NULL DEFAULT now()
);

COMMENT ON TABLE sepa_collection_entries IS
    'One row per mandate collected in a pain.008 run. The attribution key for '
    'pain.002 replies (EndToEndId), camt bookings (Btch/PmtInfId) and pain.007 '
    'reversals. Holds no IBAN — that stays on sepa_mandates for GDPR erasure.';

-- ── Recalls: stopping a collection before it settles ─────────────────────────
--
-- A pain.007 gives back a collection that **settled**. A camt.055 asks the bank
-- to stop one that has not — a run built on a mandate that turned out to be
-- revoked, a duplicated collection date, a debtor who paid by transfer in the
-- meantime. The two are different messages at different moments, and only the
-- second can still prevent the debit.
--
-- The bank answers with a camt.029 quoting the request's `Assgnmt/Id` in
-- `RslvdCase/Id`, which is why that id is this table's natural key: it is the
-- only thing the answer carries that points back here.

CREATE TABLE sepa_recalls (
    recall_id       UUID        PRIMARY KEY DEFAULT gen_random_uuid(),
    tenant          TEXT        NOT NULL,
    run_id          UUID        NOT NULL REFERENCES sepa_collection_runs (run_id) ON DELETE CASCADE,
    -- `Assgnmt/Id` of the camt.055, echoed by the camt.029 in `RslvdCase/Id`.
    assignment_id   TEXT        NOT NULL,
    -- Whether the whole submission was recalled (`GrpCxl`) or named entries.
    -- The two are mutually exclusive in the schema, so they are one column.
    scope           TEXT        NOT NULL CHECK (scope IN ('MESSAGE', 'ENTRIES')),
    -- ISO 20022 `CxlRsnInf/Rsn` — `DUPL`, `AGNT`, `CUST`, `CURR`, `UPAY`, …
    reason_code     TEXT        NOT NULL,
    camt055_xml     TEXT        NOT NULL,
    -- What the request names. A whole-message recall names none, and then
    -- `CtrlData` is absent from the XML rather than stating zero.
    entry_count     INTEGER     NOT NULL DEFAULT 0,
    total_ct        BIGINT,
    -- The bank's answer. REQUESTED until a camt.029 arrives; the other four are
    -- `Sts/Conf` verbatim (`ACCR`/`RJCR`/`PDCR`/`PACR`).
    status          TEXT        NOT NULL DEFAULT 'REQUESTED'
                    CHECK (status IN ('REQUESTED', 'ACCEPTED', 'REJECTED', 'PENDING', 'PARTIAL')),
    status_reason   TEXT,
    resolved_at     TIMESTAMPTZ,
    camt029_xml     TEXT,
    created_by      TEXT,
    created_at      TIMESTAMPTZ NOT NULL DEFAULT now(),
    -- A resolved recall has to say when, and an unresolved one must not.
    CONSTRAINT sepa_recalls_resolution CHECK (
        (status = 'REQUESTED') = (resolved_at IS NULL)
    )
);

COMMENT ON TABLE sepa_recalls IS
    'camt.055 payment cancellation requests against a submitted pain.008 run, '
    'and the camt.029 answers to them. Keyed on Assgnmt/Id, which is what a '
    'camt.029 quotes in RslvdCase/Id.';

-- The answer arrives naming only the assignment id.
CREATE UNIQUE INDEX sr_assignment ON sepa_recalls (tenant, assignment_id);
CREATE INDEX sr_run ON sepa_recalls (tenant, run_id, created_at DESC);
-- „which recalls are still open?" — the operator's list.
CREATE INDEX sr_open ON sepa_recalls (tenant, created_at DESC) WHERE status = 'REQUESTED';

-- EndToEndId is the key a pain.002 rejection names.
CREATE UNIQUE INDEX sce_e2e     ON sepa_collection_entries (tenant, end_to_end_id, run_id);
CREATE INDEX sce_run            ON sepa_collection_entries (run_id);
CREATE INDEX sce_mandate        ON sepa_collection_entries (mandate_id, created_at DESC);
-- Btch/PmtInfId matches a booked collection back to the group submitted.
CREATE INDEX sce_pmtinf         ON sepa_collection_entries (tenant, payment_info_id);
CREATE INDEX sce_open           ON sepa_collection_entries (tenant, status)
    WHERE status = 'SUBMITTED';

-- ── pain.007 SEPA Direct Debit reversals ─────────────────────────────────────
--
-- A reversal is the creditor giving a *settled* collection back — the
-- counterpart to a debtor-initiated refund (which arrives as camt.054) and to a
-- reject (which arrives as pain.002). One row per reversed entry; the XML is
-- stored on each row of the batch it belongs to, keyed by `msg_id`.

CREATE TABLE sepa_reversals (
    reversal_id     UUID        PRIMARY KEY DEFAULT gen_random_uuid(),
    tenant          TEXT        NOT NULL,
    -- The collected entry being given back.
    collection_entry_id UUID    REFERENCES sepa_collection_entries (entry_id) ON DELETE SET NULL,
    -- GrpHdr/MsgId of this reversal message, and the pain.008 it reverses.
    msg_id                   TEXT NOT NULL,
    original_msg_id          TEXT NOT NULL,
    original_payment_info_id TEXT NOT NULL,
    original_end_to_end_id   TEXT NOT NULL,
    original_amount_ct       BIGINT NOT NULL CHECK (original_amount_ct > 0),
    -- Equal to the original for a full reversal; the crate refuses more.
    reversed_amount_ct       BIGINT NOT NULL CHECK (reversed_amount_ct > 0),
    -- ISO 20022 ExternalReversalReason1Code (MS02, AM05, DUPL, CUST, …).
    reason_code     TEXT        NOT NULL,
    -- Verbatim pain.007 XML (audit + bank resubmission).
    pain007_xml     TEXT        NOT NULL,
    -- doubleentry EntryId of the compensating SEPA_STORNO (ledger schema; no FK).
    ledger_entry_id UUID,
    -- OIDC subject that authorised the reversal.
    created_by      TEXT,
    created_at      TIMESTAMPTZ NOT NULL DEFAULT now(),
    CHECK (reversed_amount_ct <= original_amount_ct)
);

COMMENT ON TABLE sepa_reversals IS
    'pain.007 SDD reversals — the creditor returning a settled collection. '
    'OrgnlTxRef is mandatory under the DK validation subset, so every field is '
    'restated from sepa_collection_entries rather than typed by an operator.';

-- One reversal per collected entry: a second attempt is a correction, not a
-- silent double refund.
CREATE UNIQUE INDEX srv_entry  ON sepa_reversals (collection_entry_id)
    WHERE collection_entry_id IS NOT NULL;
CREATE INDEX srv_tenant        ON sepa_reversals (tenant, created_at DESC);
CREATE INDEX srv_msg           ON sepa_reversals (tenant, msg_id);

-- Monthly Abschlag idempotency needs no table of its own: each Abschlag posts
-- through the ledger with a deterministic idempotency key
-- (`ABSCHLAG-{malo}-{YYYY}-{MM}`), so a scheduler restart mid-day replays as a
-- no-op in the store rather than double-booking.

-- ── Jahresabschluss idempotency ──────────────────────────────────────

CREATE TABLE jahresabschluss_runs (
    id              UUID        PRIMARY KEY DEFAULT gen_random_uuid(),
    tenant          TEXT        NOT NULL,
    malo_id         TEXT        NOT NULL,
    billing_year    SMALLINT    NOT NULL,
    annual_bill_ct  BIGINT      NOT NULL,
    sum_abschlage_ct BIGINT     NOT NULL,
    zahlbetrag_ct   BIGINT      NOT NULL, -- positive = customer owes; negative = LF refunds
    ledger_entry_id UUID,
    refund_pain001_xml TEXT,
    created_at      TIMESTAMPTZ NOT NULL DEFAULT now(),
    -- One annual settlement per (tenant, malo_id, year)
    UNIQUE (tenant, malo_id, billing_year)
);

COMMENT ON TABLE jahresabschluss_runs IS
    'Idempotency guard for annual settlement (Jahresabschluss / Schlussabrechnung §40 EnWG). '
    'Prevents double-posting when POST /jahresabschluss is called more than once per year.';

-- ── Account master-data audit log (§238 HGB traceability) ──────────────
--
-- Records every change to account master data (IBAN, billing_day, abschlag_ct, etc.)
-- Required per §238 HGB: "wer, wann, was gebucht hat" for financial records.

CREATE TABLE account_audit_log (
    id              UUID        PRIMARY KEY DEFAULT gen_random_uuid(),
    account_id      UUID        NOT NULL,
    tenant          TEXT        NOT NULL,
    malo_id         TEXT        NOT NULL,
    -- JWT sub of the operator who made the change (from OIDC claims)
    operator_sub    TEXT,
    -- HTTP endpoint that triggered the change
    action          TEXT        NOT NULL,
    -- Previous values (for rollback analysis)
    old_values      JSONB,
    -- New values written
    new_values      JSONB,
    changed_at      TIMESTAMPTZ NOT NULL DEFAULT now()
    -- INSERT-only: never UPDATE or DELETE
);

COMMENT ON TABLE account_audit_log IS
    'Account master-data change audit trail (INSERT-only). '
    'Tracks IBAN changes, Abschlag updates, and mandate registrations. '
    'Regulatory: §238 HGB Buchführungspflicht (traceability requirement).';

CREATE INDEX aal_account   ON account_audit_log (account_id, changed_at DESC);
CREATE INDEX aal_tenant    ON account_audit_log (tenant, changed_at DESC);
CREATE INDEX aal_operator  ON account_audit_log (operator_sub) WHERE operator_sub IS NOT NULL;

-- ── IBAN hash index (fast lookup even when IBAN is encrypted) ─────────────────
CREATE INDEX acct_iban_hash ON accounts (iban_hash, tenant) WHERE iban_hash IS NOT NULL;

-- The SKR 03/04 double-entry journal is not a shadow table here: it is the
-- doubleentry ledger itself. accountingd's `ledger.rs` posts each Buchungsart as a
-- balanced two-leg entry — the customer Kontokorrent (SKR 1400 subledger) against
-- a GL contra account (SKR 1200 Bank / 4000 Erlöse / 4003 Mahnerlöse / EEG-Aufwand).
-- doubleentry enforces the Soll=Haben invariant in-engine AND in its own schema
-- (a deferred constraint trigger), and additionally makes it tamper-evident.

-- ── Verzugszinsen §288 BGB (default interest on overdue invoices) ─────────────
--
-- When a customer invoice is not paid by the due date, the creditor is entitled
-- to default interest per §288 BGB:
--   B2C (§288 Abs. 1 BGB): ECB base rate + 5 percentage points
--   B2B (§288 Abs. 2 BGB): ECB base rate + 9 percentage points
--
-- Interest accrues daily from the day after the due date.
-- A MAHNGEBUEHR ledger entry is created when interest is booked.

CREATE TABLE interest_charges (
    id              UUID        PRIMARY KEY DEFAULT gen_random_uuid(),
    account_id      UUID        NOT NULL REFERENCES accounts (account_id) ON DELETE CASCADE,
    tenant          TEXT        NOT NULL,
    -- The overdue invoice reference (ledger_entry.reference_id of the RECHNUNG)
    invoice_reference TEXT,
    -- Principal amount that is overdue (from the RECHNUNG ledger entry)
    principal_ct    BIGINT      NOT NULL CHECK (principal_ct > 0),
    -- Calculated interest amount in ct
    interest_ct     BIGINT      NOT NULL CHECK (interest_ct > 0),
    -- Effective annual rate over the whole period, e.g. 12.12 (9% + ECB base
    -- 3.12%). Where the period crosses a §247 Stichtag this is what the summed
    -- segments work out to, so recomputing principal × rate × days / 36500
    -- reaches the booked figure either way; see `rate_segments`.
    rate_pct        NUMERIC(6,3) NOT NULL,
    -- Basiszinssatz in force when the Verzug began (the audit anchor)
    ecb_base_rate_pct NUMERIC(6,3) NOT NULL,
    -- Period for which interest is calculated
    period_from     DATE        NOT NULL,
    period_to       DATE        NOT NULL,
    -- § 288 Abs. 1 BGB (+ 5 Prozentpunkte) or Abs. 2 (+ 9, only where
    -- `accounts.verbraucher` records „kein Verbraucher")
    legal_basis     TEXT        NOT NULL CHECK (legal_basis IN ('§288 Abs. 1 BGB', '§288 Abs. 2 BGB')),
    -- doubleentry EntryId of the MAHNGEBUEHR entry (in the ledger schema; no FK).
    ledger_entry_id UUID,
    -- One object per §247 BGB rate in force during the period:
    -- {from, to, days, ecb_base_rate_pct, rate_pct, interest_ct}. The
    -- Basiszinssatz changes on 1 January and 1 July, so a Verzugszeitraum can
    -- span several; `rate_pct` above is the effective rate the segments add up
    -- to, and this is the breakdown a disputing customer asks for.
    rate_segments   JSONB       NOT NULL DEFAULT '[]'::jsonb,
    created_at      TIMESTAMPTZ NOT NULL DEFAULT now(),
    -- One interest charge per account and period. The MAHNGEBUEHR ledger entry
    -- is already idempotent on `interest:{malo}:{from}:{to}`, so without this
    -- the ledger stayed correct on a retry while this satellite grew a second
    -- row — and `GET /interest-charges` then showed the customer the same
    -- Verzugszinsen twice.
    UNIQUE (tenant, account_id, period_from, period_to)
);

COMMENT ON TABLE interest_charges IS
    'Verzugszinsen per §288 BGB. '
    'B2C: ECB base rate + 5pp (§288 Abs. 1). '
    'B2B: ECB base rate + 9pp (§288 Abs. 2). '
    'Linked to a MAHNGEBUEHR ledger entry when booked.';

CREATE INDEX ic_account ON interest_charges (account_id, created_at DESC);
CREATE INDEX ic_tenant  ON interest_charges (tenant, created_at DESC);

-- ── ECB base rate history (for Verzugszinsen §288 BGB calculation) ────────────
--
-- The ECB base rate (Basiszinssatz, §247 BGB) changes twice per year (Jan 1 + Jul 1).
-- This table stores the historical values for audit-accurate interest calculations.
-- Initial rows must be seeded by the operator; the service reads the current rate
-- by selecting the row with valid_from <= date ORDER BY valid_from DESC LIMIT 1.

CREATE TABLE ecb_base_rates (
    id              UUID        PRIMARY KEY DEFAULT gen_random_uuid(),
    valid_from      DATE        NOT NULL UNIQUE,
    rate_pct        NUMERIC(6,3) NOT NULL,
    source          TEXT        NOT NULL DEFAULT 'BAnz AT',
    created_at      TIMESTAMPTZ NOT NULL DEFAULT now()
);

COMMENT ON TABLE ecb_base_rates IS
    'Basiszinssatz history per §247 BGB, as announced by the Deutsche Bundesbank '
    '(derived from the ECB main refinancing rate, but a distinct German figure). '
    'Announced twice per year (Jan 1 + Jul 1); it may hold rather than move. '
    'Used for §288 BGB Verzugszinsen. An unseeded period charges no interest '
    'rather than falling back to a guessed rate.';

-- The Basiszinssatz as the Deutsche Bundesbank has announced it. It moves only
-- on 1 January and 1 July, and it does not move every time: it held at 1.27 %
-- across the 2026-01-01 Stichtag and then rose. Seeding a smooth series instead
-- of the announced one bills Verzugszinsen nobody owes.
INSERT INTO ecb_base_rates (valid_from, rate_pct, source) VALUES
    ('2025-01-01', 2.27, 'Deutsche Bundesbank, Bekanntgabe zum 01.01.2025'),
    ('2025-07-01', 1.27, 'Deutsche Bundesbank, Bekanntgabe zum 01.07.2025'),
    ('2026-01-01', 1.27, 'Deutsche Bundesbank, Bekanntgabe zum 01.01.2026 (unverändert)'),
    ('2026-07-01', 1.52, 'Deutsche Bundesbank, Bekanntgabe zum 01.07.2026');

-- ── Payment plans / Zahlungsvereinbarung ──────────────────────────────────────
--
-- A Zahlungsvereinbarung (payment plan) allows a customer in financial difficulty
-- to pay an overdue balance in structured installments without triggering Sperrung.
--
-- Lifecycle:
--   ACTIVE     → installments are due per schedule; the account is kept out of
--                the §§ 41f/41g sequence
--   COMPLETED  → every installment PAID or WAIVED
--   CANCELLED  → operator cancelled before completion
--   DEFAULTED  → an installment fell due unpaid (OVERDUE). When the plan is the
--                Ratenzahlung of an Abwendungsvereinbarung, its lock is lifted
--                with `vereinbarung_gebrochen` in the same transaction
--                (§ 41g Abs. 1 S. 11 EnWG), so the case resumes at a fresh
--                § 41f Abs. 5 Ankündigung.
--
-- The daily dunning run (`pg::run_payment_plans`) matches and defaults: cash
-- booked on the account since the plan's creation (ZAHLUNG less BANKRUECKLAST
-- and SEPA_STORNO, read from `booking_drafts`) pays the installments in
-- schedule order, recomputed absolutely each run; an installment still unpaid
-- after its due date (against `heute()`) is OVERDUE and the plan DEFAULTED.
-- COMPLETED, CANCELLED and DEFAULTED are final.
--
-- Creating a plan:  POST /api/v1/accounts/{malo_id}/payment-plans
-- Listing plans:    GET  /api/v1/accounts/{malo_id}/payment-plans
-- Cancelling:       DELETE /api/v1/payment-plans/{id}

CREATE TABLE payment_plans (
    plan_id         UUID        PRIMARY KEY DEFAULT gen_random_uuid(),
    account_id      UUID        NOT NULL REFERENCES accounts (account_id) ON DELETE CASCADE,
    tenant          TEXT        NOT NULL,
    -- Total amount covered by this plan (usually = the Kontokorrent balance at plan creation)
    total_ct        BIGINT      NOT NULL CHECK (total_ct > 0),
    -- Amount per scheduled installment
    installment_ct  BIGINT      NOT NULL CHECK (installment_ct > 0),
    -- Number of installments (total_ct / installment_ct, possibly with final adjustment)
    installment_count INTEGER   NOT NULL CHECK (installment_count >= 1),
    -- Day of month for recurring installments (1–28)
    billing_day     SMALLINT    NOT NULL CHECK (billing_day BETWEEN 1 AND 28),
    status          TEXT        NOT NULL DEFAULT 'ACTIVE'
                    CHECK (status IN ('ACTIVE', 'COMPLETED', 'CANCELLED', 'DEFAULTED')),
    -- Optional reference to the dunning_case this plan resolves
    dunning_case_id UUID        REFERENCES dunning_cases (id),
    -- The `abwendungsvereinbarung` lock this plan is the Ratenzahlung of
    -- (§ 41g Abs. 1 S. 3 Nr. 1 EnWG). Set when the plan is created; the
    -- default worker lifts it when the plan goes DEFAULTED.
    abwendung_lock_id UUID      REFERENCES dunning_locks (lock_id),
    -- When the default worker found an installment OVERDUE.
    defaulted_at    TIMESTAMPTZ,
    CHECK ((status = 'DEFAULTED') = (defaulted_at IS NOT NULL)),
    operator_sub    TEXT,
    note            TEXT,
    created_at      TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at      TIMESTAMPTZ NOT NULL DEFAULT now()
);

COMMENT ON TABLE payment_plans IS
    'Zahlungsvereinbarung: structured payment plans for overdue balances. '
    'ACTIVE plans keep the account out of the §§ 41f/41g sequence. '
    'DEFAULTED when an installment falls due unpaid; a linked Abwendungsvereinbarung '
    'lock is lifted with vereinbarung_gebrochen in the same transaction.';

CREATE INDEX pp_account ON payment_plans (account_id, status);
CREATE INDEX pp_tenant  ON payment_plans (tenant, status, created_at);

CREATE TABLE payment_plan_installments (
    id              UUID        PRIMARY KEY DEFAULT gen_random_uuid(),
    plan_id         UUID        NOT NULL REFERENCES payment_plans (plan_id) ON DELETE CASCADE,
    tenant          TEXT        NOT NULL,
    -- Installment number (1 = first)
    installment_no  INTEGER     NOT NULL,
    due_date        DATE        NOT NULL,
    amount_ct       BIGINT      NOT NULL CHECK (amount_ct > 0),
    status          TEXT        NOT NULL DEFAULT 'PENDING'
                    CHECK (status IN ('PENDING', 'PAID', 'OVERDUE', 'WAIVED')),
    -- doubleentry EntryId of the ZAHLUNG entry when paid (ledger schema; no FK).
    ledger_entry_id UUID,
    paid_at         TIMESTAMPTZ,
    created_at      TIMESTAMPTZ NOT NULL DEFAULT now(),
    -- One installment per (plan, number)
    UNIQUE (plan_id, installment_no)
);

COMMENT ON TABLE payment_plan_installments IS
    'Individual installments belonging to a payment_plan. '
    'PAID once the cash booked since the plan began covers it (ledger_entry_id = the '
    'payment that completed it); OVERDUE once due_date passes unpaid. '
    'WAIVED = operator manually waived the installment (operator_sub logged in plan).';

CREATE INDEX ppi_plan    ON payment_plan_installments (plan_id, installment_no);
CREATE INDEX ppi_due     ON payment_plan_installments (tenant, due_date)
    WHERE status = 'PENDING';

-- ── Bank import deduplication log (CAMT.054 dedup) ───────────────────────────
--
-- Every CAMT.054 bank transaction import records the bank's own transaction ID
-- here.  Re-importing the same bank file (e.g. operator error or ERP retry)
-- is detected and rejected without creating duplicate ledger entries.
--
-- The `bank_transaction_id` comes from:
--   CAMT.054 `<Ntry><NtryRef>` (entry reference) or
--   CAMT.054 `<Ntry><Dtls><Refs><EndToEndId>` (end-to-end reference)
--   Fallback: SHA-256(iban + amount + value_date + reference)

CREATE TABLE bank_import_log (
    id                  UUID        PRIMARY KEY DEFAULT gen_random_uuid(),
    tenant              TEXT        NOT NULL,
    -- Stable bank-side transaction identifier (NtryRef or EndToEndId)
    bank_transaction_id TEXT        NOT NULL,
    -- Amount in ct (for audit; not used for dedup — only bank_transaction_id is used)
    amount_ct           BIGINT      NOT NULL,
    -- IBAN of the debtor/creditor involved
    iban                TEXT,
    -- Value date of the transaction
    value_date          DATE        NOT NULL,
    -- `NtryDtls/Btch/PmtInfId` — the bank's own assertion of which submitted
    -- PmtInf group this booking aggregates. It is what matches a booked
    -- collection back to a `sepa_collection_runs` group without guessing from
    -- amounts and dates; NULL for a booking that is not a batch.
    payment_info_id     TEXT,
    -- EndToEndId of the underlying transaction, when the bank itemised it.
    end_to_end_id       TEXT,
    -- doubleentry EntryId of the ZAHLUNG/BANKRUECKLAST entry (ledger schema; no FK).
    ledger_entry_id     UUID,
    imported_at         TIMESTAMPTZ NOT NULL DEFAULT now(),
    -- One import per (tenant, bank_transaction_id)
    UNIQUE (tenant, bank_transaction_id)
);

COMMENT ON TABLE bank_import_log IS
    'CAMT.054 bank transaction deduplication log. '
    'Prevents duplicate ZAHLUNG/BANKRUECKLAST entries on re-import of the same bank file. '
    'bank_transaction_id = NtryRef or EndToEndId from the CAMT.054 <Ntry>.';

CREATE INDEX bil_tenant      ON bank_import_log (tenant, imported_at DESC);
CREATE INDEX bil_value_date  ON bank_import_log (tenant, value_date DESC);

-- ── Unzugeordnete Zahlungen ──────────────────────────────────────────────────
--
-- A booked bank line the resolution ladder attributes to no account. It is
-- money in the bank account against a receivable that stays open, so it is
-- kept until an operator assigns it (`POST /api/v1/payments/{id}/assign`,
-- which books it and closes the row in one transaction) or a later import of
-- the same line resolves it. Not in `bank_import_log`: a re-import must try the
-- ladder again, and the ledger key `bank:{bank_transaction_id}` keeps the
-- booking single whichever door books it.
CREATE TABLE unmatched_payments (
    payment_id          UUID        PRIMARY KEY DEFAULT gen_random_uuid(),
    tenant              TEXT        NOT NULL,
    bank_transaction_id TEXT        NOT NULL,
    -- The Kontokorrent sign the booking takes: negative for a Zahlungseingang,
    -- positive for a Rücklastschrift.
    ledger_ct           BIGINT      NOT NULL CHECK (ledger_ct <> 0),
    value_date          DATE        NOT NULL,
    reference           TEXT        NOT NULL,
    end_to_end_id       TEXT,
    -- Country code and the last four characters only: enough to recognise the
    -- payer's account, not enough to be one.
    iban_masked         TEXT,
    source              TEXT        NOT NULL CHECK (source IN ('flat', 'camt052', 'camt053', 'camt054')),
    received_at         TIMESTAMPTZ NOT NULL DEFAULT now(),
    assigned_at         TIMESTAMPTZ,
    malo_id             TEXT,
    -- `accounts.mp_id` of the account the line was assigned to.
    mp_id               TEXT,
    ledger_entry_id     UUID,
    -- The operator's subject, or `import` when a later import resolved it.
    assigned_by         TEXT,
    CHECK ((assigned_at IS NULL) = (ledger_entry_id IS NULL)),
    CHECK ((assigned_at IS NULL) = (malo_id IS NULL)),
    UNIQUE (tenant, bank_transaction_id)
);

CREATE INDEX up_open ON unmatched_payments (tenant, value_date) WHERE assigned_at IS NULL;

-- ── Guthaben aus Schlussrechnung (§ 40c Abs. 3 EnWG) ─────────────────────────
--
-- A Schlussrechnung that ends in a Guthaben owes the customer that amount
-- „binnen zwei Wochen" (`mako_fristen::vorlauf::guthaben_faellig`). One row per
-- invoice — keyed on (tenant, rechnungsnummer), so a redelivered event raises
-- no second item — cancelled by the invoice's Storno and closed by the payout,
-- which books it in the same transaction.
CREATE TABLE credit_payouts (
    payout_id       UUID        PRIMARY KEY DEFAULT gen_random_uuid(),
    tenant          TEXT        NOT NULL,
    rechnungsnummer TEXT        NOT NULL,
    malo_id         TEXT        NOT NULL,
    lf_mp_id        TEXT        NOT NULL,
    amount_ct       BIGINT      NOT NULL CHECK (amount_ct > 0),
    rechnungsdatum  DATE        NOT NULL,
    due_on          DATE        NOT NULL CHECK (due_on >= rechnungsdatum),
    status          TEXT        NOT NULL DEFAULT 'open'
                                CHECK (status IN ('open', 'paid', 'cancelled')),
    source_ce_id    TEXT        NOT NULL,
    created_at      TIMESTAMPTZ NOT NULL DEFAULT now(),
    closed_at       TIMESTAMPTZ,
    -- The Storno event that cancelled it, or the payout booking that paid it.
    storno_ce_id    TEXT,
    ledger_entry_id UUID,
    paid_by         TEXT,
    CHECK ((status = 'open') = (closed_at IS NULL)),
    CHECK ((status = 'paid') = (ledger_entry_id IS NOT NULL)),
    CHECK ((status = 'cancelled') = (storno_ce_id IS NOT NULL)),
    UNIQUE (tenant, rechnungsnummer)
);

CREATE INDEX cp_open ON credit_payouts (tenant, due_on) WHERE status = 'open';


-- Every ledger entry accountingd books, stored whole in the transaction of the
-- business change that causes it (`crate::booking`).
--
-- The ledger (schema `ledger`) owns its pool and joins no external
-- transaction, so a business row and its booking cannot commit together. The
-- draft is what commits with the business row; the ledger records it right
-- after the commit, idempotent by `key`, and a recovery worker books whatever a
-- crash left `offen`. `entwurf` is never recomputed: a retry rebuilds the
-- identical entry from it, where a recomputed draft would be a key conflict.
CREATE TABLE booking_drafts (
    tenant       TEXT        NOT NULL,
    -- The ledger idempotency key; doubleentry refuses one above 128 bytes.
    key          TEXT        NOT NULL CHECK (octet_length(key) BETWEEN 1 AND 128),
    -- `ledger::PostEntry`, verbatim.
    entwurf      JSONB       NOT NULL,
    status       TEXT        NOT NULL DEFAULT 'offen'
                 CHECK (status IN ('offen', 'gebucht', 'geparkt', 'verworfen')),
    -- doubleentry's rejection code of a parked draft (`301` a sealed period);
    -- NULL for a refusal accountingd made itself.
    code         INTEGER,
    -- The refusal in words, for whoever clears the parked draft.
    meldung      TEXT,
    versuche     INTEGER     NOT NULL DEFAULT 0,
    -- The ledger entry once booked (ledger schema; no FK).
    entry_id     UUID,
    -- Who discarded or rebooked a parked draft, and why.
    erledigt_von TEXT,
    grund        TEXT,
    created_at   TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at   TIMESTAMPTZ NOT NULL DEFAULT now(),
    PRIMARY KEY (tenant, key),
    CHECK ((status = 'gebucht') = (entry_id IS NOT NULL)),
    CHECK (status <> 'geparkt' OR meldung IS NOT NULL),
    CHECK (status <> 'verworfen' OR (erledigt_von IS NOT NULL AND grund IS NOT NULL))
);

CREATE INDEX booking_drafts_offen   ON booking_drafts (tenant, updated_at) WHERE status = 'offen';
CREATE INDEX booking_drafts_geparkt ON booking_drafts (tenant, created_at) WHERE status = 'geparkt';
CREATE INDEX booking_drafts_entry   ON booking_drafts (entry_id) WHERE entry_id IS NOT NULL;
