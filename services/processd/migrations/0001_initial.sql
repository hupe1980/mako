-- processd schema — Process Decision Engine
--
-- `approval_queue`: every role's decisions an operator must make — the NB's
--   escalated and held-back Anmeldungen, the LF's GPKE answers, the MSB's
--   escalated MSB-Wechsel and § 14a Steuerungsaufträge. `expires_at` carries the
--   *business* answer Frist of the process (24 h GPKE / 3-5-7-1 WT WiM /
--   10 WT GeLi Gas), never the 45-minute APERAK clock, which makod owns.
-- `anmeldung_decisions`: NB module — Anmeldung STP audit log (Accept/Reject/Escalate).
--
-- Both tables use (process_id, tenant) as idempotency key;
-- duplicate CloudEvents from the at-least-once EventBus are silently ignored.
--
-- Regulatory: §20 Abs. 1 S. 3 EnWG parity (initiator_is_affiliate).

-- ── Operator approval queue (all roles) ───────────────────────────────────────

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

CREATE TABLE approval_queue (
    id          UUID        PRIMARY KEY DEFAULT gen_random_uuid(),
    process_id  UUID        NOT NULL,
    pid         INTEGER     NOT NULL,
    request_document TEXT CHECK (btrim(request_document) <> '' AND length(request_document) <= 35),
    malo_id     TEXT,
    -- Why a person decides: `{"code": …, "params": {…}, "finding": …}`. The
    -- code is `ApprovalReasonCode`; the sentence is the reader's catalogue.
    grund       JSONB       NOT NULL CHECK (jsonb_typeof(grund -> 'code') = 'string'),
    status      TEXT        NOT NULL CHECK (status IN ('Pending','Approved','Rejected','Expired')),
    -- makod command dispatched on operator approve/reject, resolved from the
    -- trigger PID at enqueue time. NULL means this decision carries no market
    -- message.
    approve_command TEXT,
    reject_command  TEXT,
    marktrolle      TEXT,
    -- A Meldepflicht the approved answer carries with it: a message the
    -- Festlegung obliges the operator to send „unverzüglich nach dem ÜZ" of an
    -- answer an operator may hold for hours. Dispatched only after the answer
    -- itself reached makod, so it never states an outcome the market did not
    -- see. Its body is frozen at enqueue time, because the facts it states are
    -- the ones that were true when the decision was taken.
    followup_command TEXT,
    followup_payload JSONB,
    followup_deadline TIMESTAMPTZ,
    -- The approval and its ordered delivery intent commit before either HTTP call.
    approved_dispatch JSONB,
    dispatch_due_at TIMESTAMPTZ,
    confirmation_accepted_at TIMESTAMPTZ,
    last_dispatch_failure TIMESTAMPTZ,
    last_dispatch_failure_reason TEXT CHECK (last_dispatch_failure_reason IN
        ('command_refused', 'service_unavailable', 'handoff_unconfirmed')),
    CHECK ((last_dispatch_failure IS NULL) = (last_dispatch_failure_reason IS NULL)),
    CHECK (approved_dispatch IS NOT NULL OR
           (dispatch_due_at IS NULL AND confirmation_accepted_at IS NULL)),
    CHECK (approved_dispatch IS NULL OR dispatch_due_at IS NOT NULL OR confirmation_accepted_at IS NOT NULL),
    CHECK (approved_dispatch IS NULL OR
           (status = 'Approved' AND approve_command IS NOT NULL
            AND followup_command IS NOT NULL AND followup_payload IS NOT NULL)),
    CHECK ((followup_command IS NULL) = (followup_payload IS NULL)),
    CHECK ((followup_command IS NULL) = (followup_deadline IS NULL)),
    -- The bodies the two commands are dispatched with, frozen at enqueue. A
    -- held Accept carries exactly what the automatic path would have sent; an
    -- escalated decision leaves the Antwortcode to the operator, who states it
    -- on approve or reject. `makod` refuses an answer command without one.
    answer_payload JSONB,
    reject_payload JSONB,
    -- The Entscheidungsbaum the enqueuing module decided with (`E_0622`, …):
    -- an operator's Antwortcode is checked against it, because a code means
    -- something only inside its tree. NULL where the answer carries no EBD
    -- code (ESA Werteanfrage refusal, REQOTE Preisanfrage, Steuerungsauftrag).
    ablehnung_ebd TEXT,
    expires_at  TIMESTAMPTZ NOT NULL,
    created_at  TIMESTAMPTZ NOT NULL DEFAULT now(),
    decided_at  TIMESTAMPTZ,
    -- `sub` of the principal who approved or rejected. § 20 Abs. 1 EnWG parity
    -- evidence and the GoBD trail both have to say *who* decided.
    decided_by  TEXT,
    tenant      TEXT        NOT NULL,
    -- Who proposed the held answer (`{"art":"regel","name":…}`), and the
    -- SHA-256 of the RFC 8785 canonical `{command, body}` an approval would
    -- dispatch with no operator input. NULL hash: an escalation, nothing
    -- complete was proposed. A decision whose dispatched command and body hash
    -- to it is „Freigabe unverändert"; any other is „Freigabe geändert".
    vorschlag_quelle JSONB NOT NULL,
    tranche_review JSONB,
    vorschlag_sha256 TEXT,
    -- The same fingerprint of the command and body the decision dispatched,
    -- written with the claim. A proposal's fate is read off it — the body the
    -- proposal was checked for against the one that went out — never off a
    -- client's report. NULL while pending and for a decision with no message.
    gesendet_sha256 TEXT
);

COMMENT ON TABLE approval_queue IS
    'Market processes this deployment could not answer automatically, from any '
    'compiled role. One row per held decision, carrying '
    'the makod command to dispatch and the business Frist it must be dispatched '
    'within. A background worker expires Pending rows past expires_at.';

CREATE UNIQUE INDEX aq_decision ON approval_queue
    (tenant, process_id, (COALESCE(pid::text || ':' || request_document, '')));
CREATE INDEX aq_tenant_status ON approval_queue (tenant, status, expires_at, id);
CREATE INDEX aq_due_dispatch ON approval_queue (tenant, dispatch_due_at, id) WHERE dispatch_due_at IS NOT NULL;
CREATE INDEX aq_process_id    ON approval_queue (process_id);

-- ── NB Anmeldung decisions ────────────────────────────────────────────────────

CREATE TABLE anmeldung_decisions (
    id                     UUID        PRIMARY KEY DEFAULT gen_random_uuid(),
    process_id             UUID        NOT NULL,
    pid                    INTEGER     NOT NULL,
    malo_id                TEXT        NOT NULL,
    lf_mp_id               TEXT        NOT NULL,
    decision               TEXT        NOT NULL CHECK (decision IN ('Accept','Reject','Escalate')),
    -- The BDEW **Antwortcode** the decision landed on, and the Entscheidungsbaum
    -- that publishes it. Not an ERC: `ERC` is the APERAK/CONTRL processability
    -- segment. `A02` means three different things across E_0607, E_0622 and the
    -- LF's E_0609, so the code alone does not identify the finding.
    antwortcode            TEXT,
    antwortcode_ebd        TEXT,
    -- The Prüfschritt of the Entscheidungsbaum a Reject stopped at, so the
    -- audit log says where in the tree the request failed, not only how.
    pruefschritt           INTEGER CHECK (pruefschritt IS NULL OR (decision = 'Reject' AND pruefschritt > 0)),
    detail                 TEXT,
    -- Gleichbehandlung: TRUE when lf_mp_id = operator's own GLN
    initiator_is_affiliate BOOLEAN     NOT NULL DEFAULT false,
    decided_at             TIMESTAMPTZ NOT NULL DEFAULT now(),
    tenant                 TEXT        NOT NULL,
    UNIQUE (process_id, tenant)
);

COMMENT ON TABLE anmeldung_decisions IS
    'NB STP decision audit log. Written before POST /api/v1/commands to makod. '
    'decision=Escalate when mako-pruefung requires operator review — a missing grid '
    'record, or a fact the EBD needs that the projection does not carry. '
    'Evidence for the § 7a Abs. 5 EnWG Gleichbehandlungsbericht (the § 20 Abs. 1 Satz 1 duty it shows compliance with mandates no report of its own), and the STP rate KPI.';

-- STP rate KPI
CREATE INDEX ad_tenant_decided ON anmeldung_decisions (tenant, decided_at DESC);
-- §20 parity report
CREATE INDEX ad_affiliate      ON anmeldung_decisions (tenant, initiator_is_affiliate, decided_at DESC)
    WHERE initiator_is_affiliate = true;

-- ── NB Abmeldeanfragen: the Anmeldung decision that is waiting on an LFA ──────
--
-- GPKE Teil 2 Kap. 2.1.2 SD Lieferbeginn Nr. 1 Prüfschritt 4 makes the NB's answer
-- two-phase whenever the Marktlokation is already assigned: ask the incumbent
-- LFA to release it (55010, Nr. 3), then decide (Nr. 5/6) once the LFA answers
-- or its 09:00 window lapses. `E_0623` Prüfschritte 20-50 read that answer.
--
-- One row per waiting Anmeldung. `anfrage` is the serialised
-- `mako_pruefung::AnmeldungAnfrage`, because phase two re-runs the same pure
-- evaluation with one more fact — reconstructing it from columns would put a
-- second, drifting copy of the Anwendungsfall in SQL.
CREATE TABLE abmeldeanfragen (
    anmeldung_process_id   UUID        NOT NULL,
    tenant                 TEXT        NOT NULL,
    malo_id                TEXT        NOT NULL,
    lfn_mp_id              TEXT        NOT NULL,
    -- Every LFA the Anfrage went to. More than one at Geschäftsvorfall 3, where
    -- the Marktlokation is split across Tranchen and Nr. 3 asks all of them.
    lfa_mp_ids             TEXT[]      NOT NULL,
    pid                    INTEGER     NOT NULL,
    -- The replayable `AnmeldungAnfrage`; phase two adds only the LFA's answer.
    anfrage                JSONB       NOT NULL,
    -- What phase two needs to discharge the Meldepflicht zur Beendigung der
    -- Zuordnung (55037 / 44037, Nr. 10 resp. Nr. 6): the Altlieferant, the
    -- Zuordnungsende and the Sparte, as of the Anmeldung. Not derivable from
    -- `anfrage`, which carries neither the incumbent nor the
    -- Transaktionsgrundergänzung that says the object is a Tranche.
    meldung                JSONB       NOT NULL,
    -- One answer per LFA, keyed by MP-ID: {"9911111111111": {...}}.
    --
    -- A Geschäftsvorfall 3 asks every Tranchen-LFA and `E_0623` Prüfschritte
    -- 510/520 count over *all* their answers, so the row cannot be resolved by
    -- the first one to arrive. It resolves when every MP-ID in `lfa_mp_ids`
    -- has answered, or when the 09:00 window lapses and the rest are silence —
    -- which the Festlegung reads as a Zustimmung.
    --
    -- The ordinary one-LFA case is the same rule with a one-element array.
    antworten              JSONB       NOT NULL DEFAULT '{}'::jsonb,
    -- When the Anmeldung arrived, so the operator queue can size the *answer*
    -- window (11:00) rather than the Anfrage's (09:00).
    received_at            TIMESTAMPTZ NOT NULL,
    -- When the 55010 actually reached makod. The row is written *before* the
    -- Anfrage goes out, so this is what tells a redelivered Anmeldung apart from
    -- a genuine duplicate: NULL means the Anfrage never went out, nothing
    -- registered the LFA's 09:00 window, and nobody will ever resolve this row —
    -- so the redelivery must send it rather than return.
    anfrage_gesendet_at    TIMESTAMPTZ,
    created_at             TIMESTAMPTZ NOT NULL DEFAULT now(),
    -- The resolving reply freezes the verdict. Its identity remains available
    -- for redelivery until the command or operator approval is durable.
    resolved_at            TIMESTAMPTZ,
    pending_resolution     JSONB,
    -- The automatic 55037 waits for the applicant's signed receipt.
    confirmation_payload   JSONB,
    notice_payload         JSONB,
    notice_retry_at        TIMESTAMPTZ,
    CHECK (confirmation_payload IS NULL OR notice_payload IS NOT NULL),
    CHECK ((notice_payload IS NULL) = (notice_retry_at IS NULL)),
    PRIMARY KEY (anmeldung_process_id, tenant)
);

-- One NB inquiry per former supplier. The child process identifies which 55010 a receipt answers.
CREATE TABLE switch_inquiries (
    tenant TEXT NOT NULL,
    process_id UUID NOT NULL,
    application_id UUID NOT NULL,
    supplier TEXT NOT NULL,
    grid_operator TEXT NOT NULL,
    observed_at TIMESTAMPTZ NOT NULL DEFAULT statement_timestamp(),
    PRIMARY KEY (tenant, process_id),
    UNIQUE (tenant, application_id, supplier),
    FOREIGN KEY (application_id, tenant) REFERENCES abmeldeanfragen (anmeldung_process_id, tenant)
);

-- A recipient observation can arrive before the child-command acknowledgment.
CREATE TABLE switch_evidence (
    tenant TEXT NOT NULL,
    process_id UUID NOT NULL,
    event_id TEXT NOT NULL,
    kind TEXT NOT NULL CHECK (kind IN ('request', 'receipt', 'expiry')),
    grid_operator TEXT NOT NULL,
    supplier TEXT NOT NULL,
    reference TEXT NOT NULL CHECK (reference <> ''),
    archive_id TEXT CHECK (archive_id ~ '^[0-9a-f]{64}$'),
    CHECK ((kind <> 'expiry') = (archive_id IS NOT NULL)),
    occurred_at TIMESTAMPTZ NOT NULL,
    observed_at TIMESTAMPTZ NOT NULL DEFAULT statement_timestamp(),
    PRIMARY KEY (tenant, event_id)
);
CREATE INDEX switch_evidence_history ON switch_evidence (tenant, process_id, observed_at);

COMMENT ON TABLE abmeldeanfragen IS
    'NB two-phase Anmeldung decisions waiting on the LFA''s answer to a 55010. '
    'Written when mako-pruefung answers AnfrageErforderlich (GPKE Teil 2 Kap. 2.1.2 '
    'Nr. 1 Prüfschritt 4); resolved when the LFA answers 55011/55012 or its 09:00 '
    'window lapses — which the Festlegung reads as a Zustimmung, not a timeout.';

CREATE INDEX aa_notice_due ON abmeldeanfragen (tenant, notice_retry_at, anmeldung_process_id)
    WHERE notice_payload IS NOT NULL;

-- The resume path looks the row up by the MaLo the answer names.
CREATE INDEX aa_tenant_malo ON abmeldeanfragen (tenant, malo_id) WHERE resolved_at IS NULL;

-- ── EoG gap-closure case log (§36/§38 EnWG) ───────────────────────────────────
--
-- One row per Marktlokation currently (or last) in the Ersatz-/Grundversorgung
-- pipeline. Written by the eog_module on de.mako.markt.versorgung.gap-detected,
-- promoted on de.mako.markt.versorgung.eog-begonnen, expired by the daily §38
-- timer worker (3 months from eog_seit — the possibly retroactive
-- Zuordnungsbeginn, §38 Abs. 4 S. 1 EnWG).

CREATE TABLE eog_activations (
    id              BIGSERIAL   PRIMARY KEY,
    tenant          TEXT        NOT NULL,
    malo_id         TEXT        NOT NULL,
    sparte          TEXT        NOT NULL CHECK (sparte IN ('STROM', 'GAS')),
    status          TEXT        NOT NULL DEFAULT 'detected' CHECK (status IN (
                        'detected',    -- gap seen, no GV found / auto_activate off
                        'angemeldet',  -- gpke.eog.anmelden dispatched to makod
                        'active',      -- EoG running (eog-begonnen received)
                        'expiring',    -- §38 3-month maximum approaching (warned)
                        'expired',     -- 3 months elapsed — operator action required
                        'closed'       -- regular supply resumed
                    )),
    gv_mp_id        TEXT,
    eog_art         TEXT CHECK (eog_art IN ('ERSATZVERSORGUNG', 'GRUNDVERSORGUNG') OR eog_art IS NULL),
    eog_seit        DATE,
    haushaltskunde  BOOLEAN,
    detail          TEXT,
    warned_at       TIMESTAMPTZ,
    expired_at      TIMESTAMPTZ,
    created_at      TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at      TIMESTAMPTZ NOT NULL DEFAULT now(),
    UNIQUE (tenant, malo_id)
);

COMMENT ON TABLE eog_activations IS
    'NB EoG gap-closure automation case log. Timer scans active Ersatzversorgung '
    'rows daily against eog_seit + 3 months (§38 Abs. 4 S. 1 EnWG). '
    'Grundversorgung rows have no statutory maximum and never expire.';

CREATE INDEX eog_tenant_status ON eog_activations (tenant, status);
CREATE INDEX eog_timer ON eog_activations (tenant, eog_seit)
    WHERE status IN ('active', 'expiring') AND eog_art = 'ERSATZVERSORGUNG';

-- ── NB Neuanlage — the 60-Werktage Prüflauf (E_0608) ─────────────────────────
--
-- GPKE Teil 2 Kap. 2.2.2 and `E_0608` Prüfschritte 110 / 590: an Anmeldung whose
-- newly commissioned Marktlokation cannot yet be identified must **not** be
-- refused. The NB re-checks it daily for 60 Werktage and only then answers
-- `A07` / `A16` — which is why the answer window is „00:00 Uhr des 61. WT nach
-- dem ÜT" and not a day.
--
-- One row per inbound 55600 / 55601. The row exists precisely because the
-- decision is *not* a single evaluation: it is a loop with a deadline, and a
-- process that carries no state between runs has no way to remember either.

CREATE TABLE neuanlage_faelle (
    id                    UUID        PRIMARY KEY DEFAULT gen_random_uuid(),
    tenant                TEXT        NOT NULL,
    process_id            UUID        NOT NULL,
    pid                   INTEGER     NOT NULL CHECK (pid IN (55600, 55601)),
    lf_mp_id              TEXT        NOT NULL,
    -- Which `E_0608` branch answers. The two share no Antwortcode.
    marktlokationsart     TEXT        NOT NULL
                          CHECK (marktlokationsart IN ('VERBRAUCHEND', 'ERZEUGEND')),
    -- SG10 CCI+Z22 DE 7037, on an erzeugende Neuanlage: it decides whether the
    -- Vorlauffrist is the month (Direktvermarktung ab Inbetriebnahmedatum) or
    -- the Tag-vor-dem-letzten-WT rule.
    veraeusserungsform    TEXT        CHECK (veraeusserungsform IN ('Z90','Z91','Z92','Z94')),

    -- The ÜT starts the 60-Werktage clock; the Zuordnungsbeginn is what the
    -- Vorlauffrist is measured against.
    uebertragungstag      DATE        NOT NULL,
    zuordnungsbeginn      DATE        NOT NULL,
    -- Computed once from the ÜT with the BDEW-MaKo calendar: the last day on
    -- which a refusal for non-identification is still premature.
    letzter_pruefungstag  DATE        NOT NULL,

    status                TEXT        NOT NULL DEFAULT 'offen' CHECK (status IN (
                              'offen',        -- in the Prüflauf, not identified yet
                              'beantwortet',  -- answered (Bestätigung or Ablehnung)
                              'eskaliert'     -- a fact the tree needs is missing
                          )),
    -- Written by the operator or an NIS integration once the Marktlokation is
    -- identified. Until it is, the daily run defers.
    malo_id               TEXT,
    inspection            JSONB CHECK (inspection IS NULL OR (malo_id IS NOT NULL AND jsonb_typeof(inspection) = 'object')),
    -- How many daily Prüfläufe have run. Operator-visible evidence that the
    -- obligation was met, not just a counter.
    pruefungen            INTEGER     NOT NULL DEFAULT 0,
    letzte_pruefung_am    DATE,

    antwortcode           TEXT,
    detail                TEXT,
    beantwortet_at        TIMESTAMPTZ,
    created_at            TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at            TIMESTAMPTZ NOT NULL DEFAULT now(),

    -- A redelivered ORDERS/UTILMD must not open a second case.
    UNIQUE (tenant, process_id),
    -- An answered case states what it answered.
    CHECK (status <> 'beantwortet' OR antwortcode IS NOT NULL)
);

COMMENT ON TABLE neuanlage_faelle IS
    'NB Neuanlage (UTILMD 55600/55601) case log and the E_0608 60-Werktage '
    'Prüflauf. A case stays `offen` while the Marktlokation cannot be '
    'identified; the daily worker re-evaluates it and answers A07/A16 only once '
    'letzter_pruefungstag has passed.';

COMMENT ON COLUMN neuanlage_faelle.letzter_pruefungstag IS
    'ÜT + 60 Werktage (BDEW-MaKo calendar). A refusal for non-identification '
    'before this date contradicts E_0608 Prüfschritt 110/590.';

-- The daily sweep: open cases not yet checked today, oldest deadline first.
CREATE INDEX nf_pruflauf ON neuanlage_faelle (tenant, letzter_pruefungstag)
    WHERE status = 'offen';
CREATE INDEX nf_tenant_status ON neuanlage_faelle (tenant, status);

-- ── process_projections — the process read model ──────────────────────────────
--
-- One row per business process, updated on every de.mako.engine.* CloudEvent received
-- from marktd, and rebuildable from marktd's event feed (GET /api/v1/events)
-- through the same projection function.
--
-- Regulatory: the affiliate/third-party columns produce evidence for the
-- Gleichbehandlungsbericht the Gleichbehandlungsbeauftragte of a vertically
-- integrated undertaking files by 31 March each year (§ 7a Abs. 5 EnWG), over
-- the preceding calendar year. Lieferantenwechsel is one of the areas those
-- reports examine. The underlying duties are § 6a EnWG (informatorische
-- Entflechtung) and § 20 Abs. 1 Satz 1 EnWG (diskriminierungsfreier
-- Netzzugang). Export: GET /api/v1/audit/gleichbehandlung.

CREATE TABLE process_projections (
    process_id          UUID        PRIMARY KEY,
    pid                 INTEGER     NOT NULL,
    family              TEXT        NOT NULL DEFAULT '',
    workflow_name       TEXT        NOT NULL DEFAULT '',
    -- 'initiated' | 'running' | 'antwortfrist_abgelaufen' | 'completed' | 'rejected' | 'failed' | 'cancelled'
    -- Written by ProcessState::as_str; `terminal_state_sql_matches_domain`
    -- pins the SQL literals against the enum.
    state               TEXT        NOT NULL DEFAULT 'initiated',
    malo_id             TEXT,
    partner_mp_id       TEXT,
    -- The operator's own Marktrolle in this process (LF | NB | MSB | BIKO):
    -- the `marktrole` marktd derives from the workflow name
    -- (`marktrole_from_workflow`: `gpke-lf-anmeldung` → LF, `wim-*` → MSB),
    -- not the counterparty's.
    mdm_role            TEXT,
    market_reference    JSONB CHECK (jsonb_typeof(market_reference) = 'object'),
    answer_context      TEXT NOT NULL DEFAULT 'unresolved' CHECK (answer_context IN ('owed','expected','informational','unresolved')),
    -- The most human actor any event of the process named (CloudEvent
    -- `makoakteur`), ordered system < freigabe < freigabe-geaendert < person;
    -- the upsert never lowers it. NULL until an event names one.
    eingriff            TEXT
        CHECK (eingriff IN ('system','freigabe','freigabe-geaendert','person')),
    -- The business Antwortfrist is dated only for an applicable leg with a
    -- known anchor. An informational copy never enters the deadline sweep.
    deadline_at         TIMESTAMPTZ,
    -- Fundstelle for deadline_at, so an alert and a regulator's question can
    -- both name the Festlegung instead of asserting a number.
    deadline_source     TEXT,
    -- 'unknown' | 'green' | 'amber' | 'red'. 'unknown' when deadline_at IS NULL
    -- — an unread Festlegung must not read as healthy.
    deadline_risk       TEXT        NOT NULL DEFAULT 'unknown',
    -- Set by the deadline sweep worker when it has emitted
    -- de.mako.obs.deadline.approaching for this process — makes the alert idempotent
    -- (emit once per process entering the approaching window).
    deadline_alerted_at TIMESTAMPTZ,
    -- § 7a Abs. 5 EnWG parity: TRUE when the initiating Lieferant belongs to the
    -- same vertically integrated undertaking as this operator.
    initiator_is_affiliate BOOLEAN  NOT NULL DEFAULT false,
    started_at          TIMESTAMPTZ NOT NULL,
    last_event_at       TIMESTAMPTZ NOT NULL,
    -- Terminal state timestamp for cycle-time KPI reporting
    completed_at        TIMESTAMPTZ,
    erc_code            TEXT,
    -- The Antwortcode of the counterparty's business answer (SG4 STS+E01 on a
    -- UTILMD, SG2 AJT on an ORDRSP) and the tree or Codeliste it named. Not
    -- erc_code: an APERAK refuses the message, this answers the request. The
    -- two move as one pair; a list never stands without its code.
    -- Occurrence of the business reply, including when notices remain to be sent.
    answered_at         TIMESTAMPTZ,
    antwort_code        TEXT,
    antwort_codeliste   TEXT,
    tenant              TEXT        NOT NULL,
    updated_at          TIMESTAMPTZ NOT NULL DEFAULT now(),
    CONSTRAINT pp_recipient_answer_context
        CHECK (answer_context <> 'informational' OR pid = 21029),
    CONSTRAINT pp_recipient_receipt_deadline
        CHECK (pid <> 17116 OR deadline_at IS NULL
               OR (workflow_name = 'gpke-sperrung-msb' AND answer_context = 'owed'
                   AND market_reference IS NOT NULL)),
    CONSTRAINT pp_addressed_answer_deadline
        CHECK (pid NOT IN (21029, 55238, 55240, 55242) OR deadline_at IS NULL
               OR answer_context IS NOT DISTINCT FROM 'owed'
               OR (pid = 21029 AND answer_context IS NOT DISTINCT FROM 'expected')),
    CONSTRAINT pp_antwort_codeliste_has_code
        CHECK (antwort_codeliste IS NULL OR antwort_code IS NOT NULL)
);

COMMENT ON TABLE process_projections IS
    'Process-level read-model for KPI, Antwortfrist and § 7a Abs. 5 EnWG parity '
    'reporting. Updated on each de.mako.engine.* CloudEvent. One row per business process.';

COMMENT ON COLUMN process_projections.deadline_at IS
    'Business Antwortfrist (mako_fristen::antwort). NULL when no dated obligation '
    'can be established. A lapse the workflow itself observed '
    'arrives as de.mako.engine.antwortfrist.abgelaufen and lands in state = antwortfrist_abgelaufen.';

COMMENT ON COLUMN process_projections.initiator_is_affiliate IS
    '§ 7a Abs. 5 EnWG Gleichbehandlung: TRUE when the process was initiated by a '
    'Lieferant inside the operator''s own vertically integrated undertaking. '
    'Grouping key of the annual Gleichbehandlungsbericht evidence.';

COMMENT ON COLUMN process_projections.completed_at IS
    'Set when state reaches completed / rejected / failed. '
    'Used for cycle-time computation in KPI reports.';

CREATE INDEX pp_tenant       ON process_projections (tenant, state);
CREATE INDEX pp_pid_state    ON process_projections (pid, state);
CREATE INDEX pp_family       ON process_projections (tenant, family, started_at DESC);
CREATE INDEX pp_malo_id      ON process_projections (malo_id)
    WHERE malo_id IS NOT NULL;
CREATE INDEX pp_partner      ON process_projections (partner_mp_id)
    WHERE partner_mp_id IS NOT NULL;
CREATE INDEX pp_deadline     ON process_projections (deadline_at)
    WHERE deadline_at IS NOT NULL;
-- Open processes by Frist (`open_processes`): a keyset page on
-- (Frist, process_id), so a worklist page is one index range at any depth.
-- The predicate must stay TERMINAL_STATE_SQL's list.
CREATE INDEX pp_open_frist   ON process_projections
    (tenant, (COALESCE(deadline_at, 'infinity'::timestamptz)), process_id)
    WHERE state NOT IN ('completed', 'rejected', 'failed', 'cancelled');
-- Deadline sweep: open, not-yet-alerted rows ordered by deadline.
CREATE INDEX pp_deadline_unalerted ON process_projections (deadline_at)
    WHERE deadline_at IS NOT NULL AND deadline_alerted_at IS NULL;
-- KPI and Gleichbehandlungsbericht buckets: both are keyed on started_at, never
-- on updated_at. A report grouped by updated_at moves rows between calendar
-- years as later events touch them, so re-running last year's filing produces
-- different numbers — which is the one property an annual filing must not have.
CREATE INDEX pp_market_document ON process_projections
    (tenant, (market_reference->>'document'), (market_reference->>'transaction'))
    WHERE market_reference IS NOT NULL;
CREATE INDEX pp_started      ON process_projections (tenant, started_at DESC);
CREATE INDEX pp_pid_started  ON process_projections (tenant, pid, started_at);
CREATE INDEX pp_completed_at ON process_projections (completed_at)
    WHERE completed_at IS NOT NULL;
-- § 7a parity report: affiliate-initiated processes in a period
CREATE INDEX pp_affiliate    ON process_projections (tenant, initiator_is_affiliate, started_at DESC);

-- ── sperr_orders — Sperr-/Entsperrauftrag execution queue (NB role) ──────────
--
-- One row per order the Netzbetreiber has to physically carry out, and the
-- record of what was reported back to the Lieferant.
--
-- Lifecycle:
--   pending → executed   (field confirmation → IFTSTA 21039 STS Z14 erfolgreich)
--   pending → failed     (field failure      → IFTSTA 21039 STS Z13 gescheitert)
--   pending → cancelled  (withdrawn before execution; no IFTSTA)
--
-- Sources, verified against the documents rather than paraphrased:
--   * ORDERS AHB 1.1b Kap. 4.3 — Sperrauftrag 17115 / Anfrage Sperrung 17116 /
--     Entsperrauftrag 17117: BGM+Z51/Z52, DTM+203 Ausführungsdatum XOR DTM+469
--     frühestes Startdatum, IMD+7081 Z53/Z54 Arbeitszeit (Entsperrauftrag),
--     SG2 NAD+Z24 Treffpunkt, SG29 FTX+ACB freier Text.
--   * IFTSTA AHB 2.1 Kap. 7.2 — Auftragsstatus 21039: SG15 STS+Z37 (Sperren) or
--     STS+Z38 (Entsperren), DE4405 Z13 gescheitert / Z14 erfolgreich / Z32
--     abgelehnt, DE1131 EBD number, DE9013 Code des Prüfschritts, and
--     DTM+293 Fertigstellungsdatum (Muss on Z14, and ≤ the document date).
--
-- Three regulatory clocks run on one order, and GPKE Teil 2 Kap. 3.5.1.2 / 3.5.2.2
-- (BK6-24-174) states all three:
--
--   1. The **ORDRSP** answering the order: „spätester ÜT ist der 1. WT nach dem
--      ÜT" (Prozessschritt 2) → `antwort_faellig_at`, from
--      `mako_fristen::antwort`; makod escalates the lapse.
--   2. The **physical act**: „Die Sperrung der Marktlokation ist durch den NB
--      spätestens innerhalb von 6 WT nach dem frühestmöglichen Sperrtermin
--      durchzuführen" (Prozessschritt 1 Hinweis) → `ausfuehrung_faellig_am`.
--   3. The **IFTSTA 21039**: „spätester ÜT ist der 1. WT nach dem Abschluss des
--      Sperrauftrags" (Prozessschritt 5 / Entsperren Prozessschritt 4)
--      → `iftsta_faellig_am`.
--
-- Prozessschritt 5 also caps the field work: „Der NB führt bis zu zwei
-- Sperrversuche innerhalb eines Sperrauftrags durch" → `sperrversuche`.

CREATE TABLE sperr_orders (
    id                  UUID        PRIMARY KEY DEFAULT gen_random_uuid(),
    tenant              TEXT        NOT NULL,
    malo_id             TEXT        NOT NULL,
    -- Ordering counterparty: the LF that sent the ORDERS (SG2 NAD+MS).
    lf_mp_id            TEXT        NOT NULL,

    -- Picks the Entscheidungsbäume the order is answered from, and the makod
    -- process it runs in: GPKE Teil 2 Kap. 3.5 or AWH Sperrprozesse Gas.
    sparte              TEXT        NOT NULL
                        CHECK (sparte IN ('STROM', 'GAS')),
    -- BGM 1001: Z51 Sperrung | Z52 Entsperrung.
    order_type          TEXT        NOT NULL
                        CHECK (order_type IN ('sperrung', 'entsperrung')),

    -- ── Market provenance ────────────────────────────────────────────────────
    -- The ORDERS Prüfidentifikator this order came in on, and the makod process
    -- the IFTSTA 21039 must be reported into. `process_id` is NULL only for an
    -- order an operator created by hand, which has no market correspondent and
    -- therefore no IFTSTA to send.
    pruefidentifikator  INTEGER     CHECK (pruefidentifikator IN (17115, 17117)),
    process_id          TEXT,
    -- DTM+137, when the LF issued the order. makod refuses an execution before
    -- it (IFTSTA AHB 2.1 Kap. 7.2: the act follows the order it carries out),
    -- so a report naming one is refused before it is committed.
    beauftragt_at       TIMESTAMPTZ,

    -- ── When it may be carried out (ORDERS AHB, conditions [55]/[56]) ────────
    -- DTM+203 Ausführungsdatum — a fixed date the LF requires (hint [533]: a
    -- Gerichtsvollzieher may have set it), XOR DTM+469 "frühestes Startdatum",
    -- meaning "at the next possible date, but not before this one". Exactly one
    -- of the two is present on a 17115; a 17117 carries neither.
    ausfuehrung_am      DATE,
    fruehestens_am      DATE,
    CHECK (ausfuehrung_am IS NULL OR fruehestens_am IS NULL),
    -- The instant DTM+203 names. The date alone sends the technician on the
    -- right day and to nobody: a Gerichtsvollzieher waits at an hour.
    ausfuehrung_um      TIMESTAMPTZ,
    CHECK (ausfuehrung_um IS NULL OR ausfuehrung_am IS NOT NULL),

    -- IMD 7081 on the Entsperrauftrag (Muss): Z53 innerhalb der Arbeitszeit,
    -- Z54 auch außerhalb. § 41f Abs. 7 EnWG makes restoration *unverzüglich*,
    -- and this is the lever the LF has to pay for out-of-hours work.
    arbeitszeit         TEXT        CHECK (arbeitszeit IN ('innerhalb', 'auch_ausserhalb')),

    -- ── SG2 NAD+Z24 Treffpunkt — where the technician actually goes ──────────
    -- Without this the queue told the field team which Marktlokation to
    -- disconnect and not where it is.
    treffpunkt_hinweis  TEXT,
    treffpunkt_strasse  TEXT,
    treffpunkt_plz      TEXT,
    treffpunkt_ort      TEXT,
    treffpunkt_land     TEXT        CHECK (treffpunkt_land IS NULL
                                           OR treffpunkt_land ~ '^[A-Z]{2}$'),
    -- SG29 FTX+ACB — the LF's free-text hints.
    hinweis             TEXT,

    -- ── The executing system's own reference ─────────────────────────────────
    -- The work-order number of whatever carries the order out — a workforce
    -- tool's job id, an ERP order number. Stored and echoed on every
    -- `de.mako.sperr.*` event, never parsed; unique per tenant so a lookup by it
    -- names one order.
    external_ref        TEXT        CHECK (external_ref IS NULL
                                           OR length(external_ref) BETWEEN 1 AND 200),
    -- Set when `de.mako.sperr.auftrag.faellig` was announced, so the day an order
    -- may be carried out is announced once.
    due_announced_at    TIMESTAMPTZ,

    -- ── The regulatory execution window (GPKE Teil 2 Kap. 3.5.1.2 Nr. 1) ────────
    -- „…spätestens innerhalb von 6 WT nach dem frühestmöglichen Sperrtermin."
    -- Computed on insert from COALESCE(ausfuehrung_am, fruehestens_am) with the
    -- BDEW-MaKo Werktag calendar; NULL when the order names no date at all
    -- (an Entsperrauftrag carries neither), where „unverzüglich" governs.
    ausfuehrung_faellig_am DATE,
    -- Set when `de.mako.sperr.ausfuehrung.ueberfaellig` was announced, so a missed
    -- window is reported once instead of on every sweep.
    ausfuehrung_eskaliert_at TIMESTAMPTZ,

    -- ── The *Lieferant's* Vorlauffrist (GPKE Teil 2 Kap. 3.5.1.2 Nr. 1) ─────────
    -- Two windows, and the DTM the order carries tells them apart: 6 WT before
    -- the frühestmöglicher Sperrtermin for a `DTM+469` order, **12 WT** before
    -- the Sperrtermin for a `DTM+203` one, which fixes date, time and place
    -- (the Festlegung's example is a Gerichtsvollzieher) and so leaves the NB
    -- no room to reschedule.
    --
    -- Recorded, not decided: the tree refuses a short lead with A06
    -- (termingebunden) or A07 (E_0470 / E_1000 Prüfschritte 100, 110), after
    -- Prüfschritte only the operator can answer. The queue proposes the code
    -- and a person sends the answer. NULL when the order names no Sperrtermin.
    vorlauffrist_eingehalten BOOLEAN,
    -- The latest ÜT the order could have carried, so the operator sees by how
    -- much rather than only that.
    vorlauffrist_spaetester_ut DATE,

    -- ── The answer to the order (ORDRSP 19116 / 19117) ───────────────────────
    -- makod owns the answer; these columns follow its notices, so an answer
    -- given at makod directly reads the same here. An order that came from the
    -- market is no field work until `angenommen`. All NULL for an
    -- operator-created order, which nobody waits on.
    antwort_faellig_at  TIMESTAMPTZ,
    antwortcode         TEXT,
    angenommen          BOOLEAN,
    beantwortet_at      TIMESTAMPTZ,
    CHECK ((angenommen IS NULL) = (beantwortet_at IS NULL)),

    -- ── The LF's Stornierung (ORDCHG 39000, answered by ORDRSP 19128 / 19129) ─
    -- The latest one: a refused Stornierung leaves room for another. While it
    -- is unanswered the order is held back from the field.
    storno_eingegangen_at TIMESTAMPTZ,
    storno_faellig_at   TIMESTAMPTZ,
    storno_code         TEXT,
    storno_beantwortet_at TIMESTAMPTZ,
    CHECK (storno_beantwortet_at IS NULL OR storno_eingegangen_at IS NOT NULL),

    -- ── Execution ────────────────────────────────────────────────────────────
    -- `rejected`: the NB refused the order, so it was never field work.
    status              TEXT        NOT NULL DEFAULT 'pending'
                        CHECK (status IN ('pending', 'rejected', 'executed', 'failed', 'cancelled')),
    CHECK (status <> 'rejected' OR angenommen = false),
    -- GPKE Teil 2 ch. 3.5.1.2 step 5 (p. 107) and ch. 3.5.2.2 step 4 (p. 111).
    sperrversuche       INTEGER     NOT NULL DEFAULT 0
                        CHECK (sperrversuche >= 0 AND (order_type = 'entsperrung' OR sperrversuche <= 2)),
    letzter_versuch_am  TIMESTAMPTZ,
    letzter_versuch_grund TEXT,
    -- Whom the last unsuccessful visit is put down to: the Lieferant asks why,
    -- and „niemand angetroffen" and „Monteur kam nicht" are different answers.
    responsible         TEXT        CHECK (responsible IN
                                           ('customer', 'contractor', 'operator', 'nobody')),
    -- DTM+293 Fertigstellungsdatum. Muss when the outcome is Z14 erfolgreich,
    -- and condition [495] requires it to be ≤ the IFTSTA document date — so a
    -- future timestamp is refused at the API boundary, not discovered by the
    -- recipient's AHB validator.
    executed_at         TIMESTAMPTZ,
    execution_note      TEXT,
    fail_reason         TEXT,
    -- SG15 STS DE9013 "Code des Prüfschritts" from the EBD cluster matching the
    -- outcome. Muss in the IFTSTA, so a failure reported as free text alone
    -- cannot be turned into a valid message.
    pruefschritt_code   TEXT,
    CHECK (status <> 'executed' OR executed_at IS NOT NULL),
    CHECK (status <> 'failed'   OR fail_reason IS NOT NULL),
    -- When the order was withdrawn. An `executed_at` on a cancelled order is an
    -- execution reported after the withdrawal: the supply was interrupted
    -- whatever the queue says, so the report is kept beside the withdrawal and
    -- announced as `de.mako.sperr.ausfuehrung.nach-storno` for a person to resolve.
    cancelled_at        TIMESTAMPTZ,
    CHECK (status <> 'cancelled' OR cancelled_at IS NOT NULL),

    -- ── IFTSTA 21039 dispatch ────────────────────────────────────────────────
    -- `iftsta_dispatched_at IS NULL` on a terminal order is the one state that
    -- needs work: the LF's gpke-sperrung-lf process cannot close without it.
    -- The IFTSTA itself is an `event_outbox` command committed with the
    -- outcome (key `processd-sperr-iftsta-<id>`); its delivery stamps
    -- `iftsta_dispatched_at`, and its attempts and last error are read off the
    -- command.
    -- „…spätester ÜT ist der 1. WT nach dem Abschluss des Sperrauftrags"
    -- (GPKE Teil 2 Kap. 3.5.1.2 Nr. 5 / Kap. 3.5.2.2 Nr. 4). Set when the order turns
    -- terminal; an outstanding IFTSTA past this date is a missed Frist, not
    -- merely a queue backlog.
    iftsta_faellig_am   DATE,
    iftsta_ref          TEXT,
    iftsta_dispatched_at TIMESTAMPTZ,
    iftsta_escalated_at TIMESTAMPTZ,

    created_at          TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at          TIMESTAMPTZ NOT NULL DEFAULT now(),

    -- One order per inbound market process. An ORDERS redelivered over AS4 must
    -- not put a second disconnection in front of the field team.
    UNIQUE (tenant, process_id)
);

COMMENT ON TABLE sperr_orders IS
    'Sperr-/Entsperrauftrag execution queue (NB role). Fed by inbound ORDERS '
    '17115/17117 and by operators; drained by the field team. Terminal orders '
    'are reported to the LF with IFTSTA 21039 (AHB 2.1 Kap. 7.2).';

COMMENT ON COLUMN sperr_orders.iftsta_dispatched_at IS
    'When the IFTSTA 21039 command reached makod. NULL on a terminal order means '
    'the Lieferant has not been told the outcome — the outbox is still '
    'delivering it, or dead-lettered it and de.mako.sperr.iftsta.ausstehend was emitted.';

CREATE UNIQUE INDEX so_external_ref ON sperr_orders (tenant, external_ref)
    WHERE external_ref IS NOT NULL;
CREATE INDEX so_tenant_status ON sperr_orders (tenant, status);
CREATE INDEX so_malo_status   ON sperr_orders (malo_id, status);
-- Field-dispatch scan: what the LF asked for, soonest first. COALESCE folds the
-- fixed and the earliest date into the one ordering key a dispatcher works from.
CREATE INDEX so_pending_due   ON sperr_orders (tenant, COALESCE(ausfuehrung_am, fruehestens_am))
    WHERE status = 'pending';
-- The Kap. 3.5.1.2 Nr. 1 execution-window sweep: which pending orders are past the
-- 6-Werktage deadline the Festlegung sets, soonest first.
-- Orders the LF sent too late — the operator queue, and the number a
-- Lieferantenrahmenvertrag review asks about.
CREATE INDEX so_vorlauf_verletzt ON sperr_orders (tenant, created_at DESC)
    WHERE vorlauffrist_eingehalten = false;
CREATE INDEX so_pending_frist ON sperr_orders (tenant, ausfuehrung_faellig_am)
    WHERE status = 'pending' AND ausfuehrung_faellig_am IS NOT NULL
      AND ausfuehrung_eskaliert_at IS NULL;
-- Orders whose answer the LF still waits for, by Frist.
CREATE INDEX so_antwort_offen ON sperr_orders (tenant, antwort_faellig_at)
    WHERE status = 'pending' AND process_id IS NOT NULL AND beantwortet_at IS NULL;
-- Terminal orders still owing their IFTSTA, by Frist — the escalation sweep.
CREATE INDEX so_iftsta_open   ON sperr_orders (tenant, iftsta_faellig_am)
    WHERE status IN ('executed', 'failed') AND iftsta_dispatched_at IS NULL;

-- ── Feldaufträge ─────────────────────────────────────────────────────────────
-- One row per piece of work that needs a person on site (`crate::feld`). A
-- workforce tool, an ERP or a person in the Desk works it; the tool's own data
-- (staff, routes) stays there.
CREATE TABLE feldauftraege (
    id                  UUID        PRIMARY KEY DEFAULT gen_random_uuid(),
    tenant              TEXT        NOT NULL,
    art                 TEXT        NOT NULL
                        CHECK (art IN ('zaehlereinbau', 'zaehlerwechsel', 'imsys_einbau',
                                       'inbetriebsetzung', 'technikaenderung')),
    -- Whose work it is: only callers of this Marktrolle see the order.
    rolle               TEXT        NOT NULL CHECK (rolle IN ('NB', 'MSB')),
    sparte              TEXT        NOT NULL CHECK (sparte IN ('STROM', 'GAS')),
    status              TEXT        NOT NULL
                        CHECK (status IN ('angelegt', 'vergeben', 'terminiert',
                                          'erledigt', 'gescheitert', 'storniert')),

    malo_id             TEXT,
    melo_id             TEXT,
    geraetenummer       TEXT,
    strasse             TEXT,
    plz                 TEXT,
    ort                 TEXT,
    -- ISO 3166-2:DE without the prefix: it decides the holidays of the visit.
    bundesland          TEXT        CHECK (bundesland ~ '^[A-Z]{2}$'),
    zugang              TEXT,

    fruehestens_am      DATE,
    spaetestens_am      DATE,
    CHECK (spaetestens_am >= fruehestens_am),
    -- What sets the window: a message, a contract, a statute.
    fenster_quelle      TEXT,

    beschreibung        TEXT,
    -- `PIA+5` Produkt-Codes of a market order.
    produkte            TEXT[]      NOT NULL DEFAULT '{}',
    external_ref        TEXT,
    termin_von          TIMESTAMPTZ,
    termin_bis          TIMESTAMPTZ,
    CHECK ((termin_von IS NULL) = (termin_bis IS NULL)),

    -- The makod process of a market order, whose ordering party waits for the
    -- outcome. All NULL for an order opened by hand.
    process_id          UUID,
    partner_mp_id       TEXT,
    auftragsreferenz    TEXT,
    CHECK ((process_id IS NULL) = (partner_mp_id IS NULL)
           AND (process_id IS NULL) = (auftragsreferenz IS NULL)),

    -- The posted result, checked against the schema of `art`. NULL on an order
    -- closed at makod directly.
    ergebnis            JSONB,
    besuch_am           DATE,
    gemeldet_at         TIMESTAMPTZ,
    storno_grund        TEXT,
    -- A result for an order withdrawn before it came in: kept, never applied.
    ergebnis_nach_storno JSONB,
    abgeschlossen_at    TIMESTAMPTZ,
    CHECK ((abgeschlossen_at IS NULL) = (status IN ('angelegt', 'vergeben', 'terminiert'))),
    CHECK (ergebnis IS NULL OR status IN ('erledigt', 'gescheitert')),
    CHECK ((storno_grund IS NULL) = (status <> 'storniert')),
    CHECK (ergebnis_nach_storno IS NULL OR status = 'storniert'),

    created_at          TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at          TIMESTAMPTZ NOT NULL DEFAULT now(),
    -- One visit per market process, whatever the fan-out redelivers.
    UNIQUE (tenant, process_id)
);
CREATE UNIQUE INDEX feldauftraege_external_ref ON feldauftraege (tenant, external_ref)
    WHERE external_ref IS NOT NULL;
CREATE INDEX feldauftraege_offen ON feldauftraege (tenant, spaetestens_am)
    WHERE abgeschlossen_at IS NULL;

-- ── Klärfälle ────────────────────────────────────────────────────────────────
-- One case per message mako could not bring to its end (`crate::klaerfall`).
-- Cause and action come from code tables (ERC, dead-letter reasons, the
-- Entscheidungsbaum of a refusal), never from a model; the due date is read
-- from process_projections.deadline_at, so it has one source. Only codes are
-- stored: a counterparty's free text never reaches a case.
CREATE TABLE klaerfaelle (
    approval_id UUID REFERENCES approval_queue(id),
    id              UUID        PRIMARY KEY,
    tenant          TEXT        NOT NULL,
    -- The message the signal concerns; `process:<id>` for a refusal, a lapse
    -- or a Freigabe; `dead-letter:<reason>` for a dead letter that names no
    -- message, so a flood of them from one partner is one case.
    message_ref     TEXT        NOT NULL,
    -- The MP-ID that sent the signal (the APERAK's or the dead letter's
    -- sender); null for a signal about a process, which names no sender.
    -- Part of the key: a message_ref is only unique per partner, so an APERAK
    -- from another partner citing the same reference opens its own case and
    -- never attaches to or closes this one.
    partner_mp_id   TEXT,
    process_id      UUID,
    pid             INTEGER,
    -- Every origin attached, the first one first.
    origins         TEXT[]      NOT NULL
        CHECK (cardinality(origins) > 0
               AND origins <@ ARRAY['aperak','dead_letter','refusal','frist_missed','operator_decision']::text[]),
    -- The first cause stands; a later signal attaches, it does not rewrite.
    ursache_code    TEXT        NOT NULL,
    ursache_liste   TEXT        NOT NULL,
    aktion          TEXT        NOT NULL
        CHECK (aktion IN ('retry_with_correction','escalate_to_operator','abort_process','wait_and_retry')),
    hinweis         TEXT        NOT NULL,
    state           TEXT        NOT NULL DEFAULT 'open'
        CHECK (state IN ('open','resolved','dispatched')),
    occurrences     INTEGER     NOT NULL DEFAULT 1,
    opened_at       TIMESTAMPTZ NOT NULL,
    observed_at     TIMESTAMPTZ NOT NULL DEFAULT statement_timestamp(),
    last_signal_at  TIMESTAMPTZ NOT NULL,
    -- An approval_queue row's expires_at: the Frist less the operator's
    -- headroom, kept apart from the Frist itself (due_at is read from the
    -- read model).
    operator_window_ends_at TIMESTAMPTZ,
    -- The person working the case; the owner is the Marktrolle regardless.
    assignee        TEXT,
    -- The authenticated principal that resolved or dispatched the case.
    decided_by      TEXT,
    closed_at       TIMESTAMPTZ,
    CHECK ((state = 'open') = (closed_at IS NULL))
);
-- One OPEN case per key: once a case is closed, the next signal for the same
-- message opens a new one rather than counting into a closed case.
CREATE UNIQUE INDEX klaerfaelle_key ON klaerfaelle (tenant, partner_mp_id, message_ref)
    NULLS NOT DISTINCT WHERE state = 'open';
CREATE INDEX klaerfaelle_open ON klaerfaelle (tenant, opened_at) WHERE state = 'open';
-- A Freigabe has one originating case, including after its inbox entry closes.
CREATE UNIQUE INDEX klaerfaelle_decision ON klaerfaelle (tenant, approval_id)
    WHERE approval_id IS NOT NULL;

-- Every step taken on a case, by the authenticated principal: assign,
-- resolve and dispatch each append a row; a dispatch journals the proposed
-- command beside the one sent and the reason an override needs.
CREATE TABLE klaerfall_verlauf (
    id              BIGSERIAL   PRIMARY KEY,
    klaerfall_id    UUID        NOT NULL REFERENCES klaerfaelle (id),
    tenant          TEXT        NOT NULL,
    at              TIMESTAMPTZ NOT NULL,
    akteur          TEXT        NOT NULL,
    schritt         TEXT        NOT NULL
        CHECK (schritt IN ('assign','resolve','dispatch')),
    vorgeschlagen   TEXT,
    befehl          TEXT,
    begruendung     TEXT,
    assignee        TEXT
);
CREATE INDEX klaerfall_verlauf_case ON klaerfall_verlauf (tenant, klaerfall_id, at);

-- One row per `Idempotency-Key` a decision route has seen (`POST
-- /api/v1/queue/{id}/approve|reject`, `POST /api/v1/klaerfaelle/{id}/dispatch`):
-- the fingerprint of the request it came with and the first answer, which a
-- resend with the same request is given again. `status` is NULL while the
-- first request is still being decided. Rows older than a day are pruned on
-- the next claim.
CREATE TABLE decision_idempotency (
    tenant       TEXT        NOT NULL,
    key          TEXT        NOT NULL,
    fingerprint  TEXT        NOT NULL,
    status       SMALLINT,
    content_type TEXT,
    response     BYTEA,
    created_at   TIMESTAMPTZ NOT NULL DEFAULT now(),
    PRIMARY KEY (tenant, key)
);

-- A locally installed review generation is immutable. The head serializes imports
-- with decisions so a reader cannot acknowledge a superseded assessment.
CREATE TABLE shadow_review_head (
    tenant TEXT NOT NULL, nb TEXT NOT NULL, scope TEXT NOT NULL,
    generation BIGINT NOT NULL CHECK (generation > 0),
    digest TEXT NOT NULL,
    PRIMARY KEY (tenant, nb, scope)
);
CREATE TABLE shadow_review_resolution (
    tenant TEXT NOT NULL, nb TEXT NOT NULL, scope TEXT NOT NULL,
    generation BIGINT NOT NULL, occurrence TEXT NOT NULL,
    disposition TEXT NOT NULL CHECK (disposition IN ('alt_falsch', 'mako_korrigiert')),
    actor TEXT NOT NULL, reason TEXT NOT NULL, evidence TEXT NOT NULL,
    recorded_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    PRIMARY KEY (tenant, nb, scope, occurrence, generation),
    FOREIGN KEY (tenant, nb, scope) REFERENCES shadow_review_head (tenant, nb, scope)
);

CREATE TABLE shadow_review_generation (
    tenant TEXT NOT NULL, nb TEXT NOT NULL, scope TEXT NOT NULL,
    generation BIGINT NOT NULL, content_digest TEXT NOT NULL, packet JSONB NOT NULL,
    corrections TEXT[] NOT NULL,
    PRIMARY KEY (tenant, nb, scope, generation),
    UNIQUE (tenant, nb, scope, content_digest),
    FOREIGN KEY (tenant, nb, scope) REFERENCES shadow_review_head (tenant, nb, scope)
);
