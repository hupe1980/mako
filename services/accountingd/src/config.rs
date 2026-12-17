//! Configuration for `accountingd`.

use secrecy::SecretString;
use serde::Deserialize;

/// Who may issue the bank instruction for a feed-in credit.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq)]
#[serde(rename_all = "lowercase")]
pub enum EegPayoutMode {
    #[default]
    Manual,
    Automatic,
    Konto,
}

/// EEG Einspeisevergütung payout configuration (`[eeg]` table in TOML).
///
/// Controls whether `accountingd` automatically generates SEPA Credit Transfer
/// pain.001 XML when `de.mako.eeg.verguetung.berechnet` is received from `einsd`.
///
/// ## SCT Inst vs SCT CORE
///
/// | Mode | TOML | Payment type | Settlement | Regulatory basis |
/// |---|---|---|---|---|
/// | SCT Inst | `sepa_instant = true` | SCT_INST | <10 seconds | EU Reg 2024/886 |
/// | SCT CORE | `sepa_instant = false` | SCT_CORE | D+1 | SEPA Rulebook |
///
/// §25 Abs. 1 EEG 2023: Vergütung must be credited *"unverzüglich nach Ende des Monats"*.
/// SCT Inst satisfies this stronger than CORE (D+1 effectively means D+2 across weekends).
///
/// ## Who pays
///
/// § 19 Abs. 1 EEG 2023: Anlagenbetreiber „haben für den in diesen Anlagen
/// erzeugten Strom gegen den Netzbetreiber einen Anspruch auf 1. die
/// Marktprämie nach § 20, 2. eine Einspeisevergütung …, 3. einen
/// Mieterstromzuschlag …". Every EEG payout is therefore the Netzbetreiber's:
/// its account with the Anlagenbetreiber is kept under `nb_mp_id`, and the
/// pain.001 debits `debtor_iban` in the name `debtor_name`. Neither falls back
/// to the Lieferant's `lf_mp_id` or `creditor_name` — the Netzbetreiber is
/// often a legal entity of its own.
///
/// ## Example config
///
/// ```toml
/// [eeg]
/// nb_mp_id       = "9900357000004"      # the Netzbetreiber that owes the payouts
/// debtor_name    = "Stadtwerke Musterstadt GmbH"
/// sepa_instant   = true
/// payout_mode    = "automatic"
/// debtor_iban    = "env:NB_BANK_IBAN"   # the Netzbetreiber's bank account (debit side)
/// bank_submit_url = "https://banking-adapter.internal/api/v1/pain001"
/// bank_api_key   = "env:BANK_API_KEY"
/// ```
#[derive(Debug, Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub struct EegConfig {
    /// Use SEPA Instant Credit Transfer (pain.001.001.09 / SCT Inst) for EEG payouts.
    ///
    /// When `true`, the pain.001 XML carries `<LclInstrm><Cd>INST</Cd></LclInstrm>`
    /// and the bank adapter must support SCT Inst.  Default: `false` (SCT CORE).
    #[serde(default)]
    pub sepa_instant: bool,

    /// Local manual or automatic transfers, or payment exclusively by konto.
    #[serde(default)]
    pub payout_mode: EegPayoutMode,

    /// The Netzbetreiber whose EEG payables this ledger keeps — its BDEW- or
    /// DVGW-Codenummer, the `accounts.mp_id` every EEG plant account is kept
    /// under. Absent, an EEG receipt is refused (`503 eeg_nb_not_configured`)
    /// and redelivered once it is set.
    pub nb_mp_id: Option<String>,

    /// The Netzbetreiber's legal name as SEPA debtor (`Dbtr/Nm` of every EEG
    /// pain.001). Absent, a payout is refused (`503 eeg_debtor_not_configured`).
    pub debtor_name: Option<String>,

    /// The Netzbetreiber's postal address (`Dbtr/PstlAdr` of every EEG
    /// pain.001), in the structured ISO 20022 form of `[creditor_address]`.
    /// Absent, the pain.001 carries no debtor address.
    #[serde(default)]
    pub debtor_address: crate::sepa::AddressParts,

    /// IBAN of the Netzbetreiber's bank account (debtor / sending account for
    /// EEG payouts).
    ///
    /// **Required** in automatic mode.  Must be a valid SEPA IBAN.
    /// The service validates this at startup and refuses to auto-generate pain.001
    /// when this is absent or invalid.
    pub debtor_iban: Option<String>,

    /// Bank adapter base URL for automatic pain.001 submission.
    ///
    /// When configured, `accountingd` POSTs the pain.001 XML to this URL
    /// immediately after generation and sets `submitted_at` in `eeg_payout_orders`.
    ///
    /// Expected: `POST {bank_submit_url}` with `Content-Type: application/xml`
    /// and `Authorization: Bearer {bank_api_key}` returns 200–204 on acceptance.
    pub bank_submit_url: Option<String>,

    /// Bearer API key for the bank adapter.  Use `"env:VAR_NAME"` for secret injection.
    pub bank_api_key: Option<String>,
}

/// The LF department reachable by the NB for a suspension or restoration.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DisconnectionContact {
    pub name: String,
    pub email: String,
}

impl DisconnectionContact {
    pub(crate) fn wire(&self) -> serde_json::Value {
        serde_json::json!({"name":self.name,"channels":[{"qualifier":"EM","address":self.email}]})
    }
}

#[derive(Debug, Clone, Copy, Deserialize, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RestorationHours {
    WorkingHours,
    IncludingOutsideWorkingHours,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AccountingdConfig {
    /// `[database]` block — connection URL plus pool tuning. The daemon runner
    /// connects a tuned pool (with `application_name = "accountingd"`) from this.
    pub database: mako_service::config::DatabaseConfig,

    /// `[http]` — the listen address. Defaults to every interface on `9380`.
    #[serde(default = "default_http")]
    pub http: mako_service::config::HttpConfig,

    /// Tenant identifier — data-isolation key written to every database row.
    /// Typically the operator's BDEW- or DVGW-Codenummer, but any stable unique
    /// string is valid.
    pub tenant: String,

    /// The Lieferant whose customer accounts this ledger keeps: its MP-ID as
    /// Lieferant, and the `lf_mp_id` a request or event that names none is
    /// booked under. Never the tenant — „Für jede Sparte (Gas bzw. Strom) und
    /// jede Rolle hat ein Marktteilnehmer genau eine MP-ID" (Identifikatoren
    /// AWH V1.2 Kap. 2.1), so the Lieferant's code is a setting of its own.
    pub lf_mp_id: String,

    /// ERP / portal webhook URL — receives outbound CloudEvents:
    /// `de.mako.accounting.payment.due`, `de.mako.accounting.mahnung.issued`,
    /// `de.mako.accounting.sperrauftrag`, `de.mako.accounting.bankruecklast`.
    pub erp_webhook_url: Option<String>,

    /// Verification key for incoming ledger events.
    pub inbound_webhook_secret: Option<SecretString>,

    /// HMAC-SHA256 signing secret for outbound webhooks (never logged).
    pub erp_hmac_secret: Option<SecretString>,

    /// Secret keying the IBAN lookup hash (`accounts.iban_hash`). The hash indexes
    /// CAMT.054 matching without exposing plaintext; keying it stops the small IBAN
    /// keyspace being enumerated offline from a stored hash. Absent → an unkeyed
    /// hash with a startup warning (dev only). Use `"env:VAR_NAME"` for injection.
    pub iban_hash_secret: Option<SecretString>,

    /// `makod` base URL — where the §§41f/41g sequence puts its market messages.
    ///
    /// Phase 3 dispatches `gpke.sperrung.beauftragen` (**ORDERS 17115**) and
    /// Phase 4 `gpke.entsperrung.beauftragen` (**ORDERS 17117**). Both are
    /// regulated LF→NB messages, so they travel over the market channel — not as
    /// an HTTP call into the grid operator's own work queue, which produced no
    /// ORDRSP, no IFTSTA 21039 and no process to correlate them with.
    ///
    /// Absent → the §§41f/41g sequence does not run at all.
    pub makod_url: Option<String>,

    /// Bearer key for the `makod` command API. Use `"env:VAR_NAME"`.
    pub makod_api_key: Option<SecretString>,
    /// LF contact carried in SG3 CTA/COM of ORDERS 17115 and 17117.
    pub disconnection_contact: Option<DisconnectionContact>,
    /// Customer contact address for a disproportionality notice (EnWG § 41f(1)).
    pub disconnection_customer_contact: Option<String>,
    /// Working-hours instruction on ORDERS 17117.
    pub restoration_hours: Option<RestorationHours>,

    /// § 41f Abs. 6 EnWG — the **voraussichtlichen Unterbrechungskosten** in ct,
    /// stated on both the Androhung and the Ankündigung.
    ///
    /// § 41f Abs. 7 S. 2 permits a Pauschale, provided it stays nachvollziehbar
    /// and does not exceed the actual cost. Both notice costs must be explicit.
    pub sperrkosten_ct: Option<i64>,

    /// § 41f Abs. 6 EnWG — the **voraussichtlichen Wiederherstellungskosten** in
    /// ct (the Entsperrpauschale), stated on both notices. Same Pauschale rule as
    /// [`AccountingdConfig::sperrkosten_ct`].
    pub entsperrkosten_ct: Option<i64>,

    /// Minimum undisputed arrears to open the disconnection sequence (§41f Abs. 3
    /// **Satz 2** EnWG: the Zahlungsverzug must be ≥ 100 EUR). Default: 10_000 ct.
    ///
    /// This is the absolute floor. The §41f Abs. 3 **Satz 1** consumption-relative
    /// gate (arrears ≥ 2× the agreed monthly Abschlag `accounts.abschlag_ct`; or,
    /// when no Abschlag is agreed, ≥ ⅙ of the most recent expected annual bill
    /// `jahresabschluss_runs.annual_bill_ct`) is **not** configurable. A case must
    /// clear *both* gates; with no consumption basis on record it is
    /// conservatively excluded.
    ///
    /// Both gates are re-evaluated against the live ledger at **every** phase of
    /// the sequence — not once when the dunning case was opened — and they measure
    /// only the open *supply* debt: Mahngebühren and Verzugszinsen are
    /// Verzugsschaden and are excluded, so the dunning process cannot manufacture
    /// its own justification by fee-ing a customer over the floor.
    pub sperrung_threshold_ct: Option<i64>,

    /// Personal OIDC subjects allowed to approve an announced interruption as LF.
    #[serde(default)]
    pub suspension_reviewers: Vec<String>,

    /// Sperrandrohung → Sperrankündigung Frist (§41f Abs. 1 EnWG: **4 Wochen**).
    /// Calendar days between the Androhung and the earliest Ankündigung. Default: 28.
    pub sperrandrohung_frist_days: Option<i64>,

    /// Sperrankündigung → Sperrauftrag Frist (§41f Abs. 5 EnWG: **8 Werktage**,
    /// briefliche Mitteilung). Werktage between the Ankündigung and the earliest
    /// physical interruption. Allow time for postal delivery. Default: 8.
    pub sperrankuendigung_frist_werktage: Option<i64>,

    /// The Mahngebühr each automatic Mahnung charges, in ct, one per Mahnstufe.
    /// The operator's decision: with `dunning_auto_enabled = true` each is
    /// **required** and at least 0 (`0` charges none), and the daemon refuses
    /// to start without them.
    pub dunning_fee_stufe1_ct: Option<i64>,
    pub dunning_fee_stufe2_ct: Option<i64>,
    pub dunning_fee_stufe3_ct: Option<i64>,

    /// The Zahlungsfrist each automatic Mahnung states, in calendar days from
    /// the day it is issued — one per Mahnstufe. The operator's decision, as
    /// `due_days` is on a manual escalation: with `dunning_auto_enabled = true`
    /// each is **required** and at least 1, and the daemon refuses to start
    /// without them.
    pub dunning_zahlungsfrist_stufe1_tage: Option<u16>,
    pub dunning_zahlungsfrist_stufe2_tage: Option<u16>,
    pub dunning_zahlungsfrist_stufe3_tage: Option<u16>,

    /// Days between issuing a Rechnung and sending Mahnstufe 1 (default: 30).
    pub dunning_grace_days: Option<i64>,

    /// IBAN of the LF's bank account used as SEPA creditor.
    /// **Required** for pain.008 generation — the service will refuse to generate
    /// pain.008 XML when this is absent or contains an invalid IBAN.
    pub creditor_iban: Option<String>,

    /// The LF's legal name: `<Cdtr><Nm>` of a pain.008 and the sender of a
    /// Mahnung. Absent, each of them is refused —
    /// the tenant is an isolation key, not a name a bank or customer may read.
    pub creditor_name: Option<String>,

    /// SEPA Creditor Identifier (Gläubiger-ID, EPC AT-02 / ISO 20022 CdtrId).
    ///
    /// Mandatory for pain.008 SDD. Format: `DE98ZZZ09999999999`
    /// Issued by the Bundesbank: <https://extranet.bundesbank.de/scp/>
    ///
    /// When absent, pain.008 generation is **blocked** (hard error at startup
    /// and at generation time) to prevent bank batch rejections.
    pub creditor_id: Option<String>,

    /// BIC of the bank the pain.008 files are submitted to.
    ///
    /// A camt.055 recall is *addressed* — `Assgnmt/Assgne` is the institution
    /// being asked to stop the collection — so a recall cannot be built without
    /// it. It is not needed to submit a pain.008, which is why it is optional:
    /// `POST /api/v1/sepa/recalls` answers `503` naming it when it is absent.
    pub debtor_agent_bic: Option<String>,

    /// pain.008 (SEPA Direct Debit) schema version the bank requires, e.g.
    /// `pain.008.001.08` (current, default) or `pain.008.001.02` (EPC version
    /// accepted by many banks until Nov 2023). Absent → the crate default.
    /// An unknown value is a hard error at startup.
    pub pain008_schema: Option<String>,

    /// pain.001 (SEPA Credit Transfer) schema version the bank requires, e.g.
    /// `pain.001.001.09` (current, default) or `pain.001.001.03` (pre-2023 EPC).
    /// Absent → the crate default. An unknown value is a hard error at startup.
    pub pain001_schema: Option<String>,

    /// The operator's own postal address (`[creditor_address]`).
    ///
    /// Emitted as `Cdtr/PstlAdr` in pain.008 — the LF's own legal entity. The
    /// EEG pain.001 is the Netzbetreiber's and names its own debtor address
    /// (`[eeg] debtor_address`).
    ///
    /// ## Structured, or absent
    ///
    /// accountingd emits the structured ISO 20022 form, whose required
    /// elements are `town` and `country` (see [`crate::sepa::AddressParts`]
    /// for the EPC rule). The block may be omitted entirely — but not filled
    /// in halfway: street or post code without town and country is a hard
    /// error, because an address someone configured and the bank never
    /// received is a failure nobody sees.
    ///
    /// ```toml
    /// [creditor_address]
    /// street          = "Musterstraße"
    /// building_number = "12"
    /// post_code       = "10115"
    /// town            = "Berlin"
    /// country         = "DE"
    /// ```
    #[serde(default)]
    pub creditor_address: crate::sepa::AddressParts,

    /// `outputd` base URL — the customer-communications daemon that renders
    /// and delivers the Mahnung.
    ///
    /// Absent → dunning cases still escalate and **no document is
    /// produced**: a deployment without an ERP webhook then walks customers to
    /// Mahnstufe 3 and on into the §§ 41f/41g disconnection sequence with
    /// nothing ever sent to them. Configure it, or configure `erp_webhook_url` and let the ERP send
    /// the letters off the CloudEvent.
    pub outputd_url: Option<String>,

    /// Bearer key for `outputd`. Use `"env:VAR_NAME"`.
    pub outputd_api_key: Option<SecretString>,

    /// `vertragd` base URL — the contract registry that knows **who** a
    /// Marktlokation's customer is.
    ///
    /// `accountingd` keys everything on a MaLo and deliberately holds no
    /// customer master: no name, no postal address, no e-mail (`vertragd` is
    /// the platform's one OIDC-to-MaLo boundary). Required alongside
    /// `outputd_url`: a Mahnung with no addressee is not Textform
    /// (§ 126b BGB), so without this no document is issued.
    pub vertragd_url: Option<String>,

    /// Bearer key for `vertragd`. Use `"env:VAR_NAME"`.
    pub vertragd_api_key: Option<SecretString>,

    /// Run the annual **Jahresabschluss** automatically (§ 40b Abs. 1 EnWG).
    ///
    /// Default: `false`. When on, a daily worker settles every account whose
    /// previous year has no `jahresabschluss_runs` row, starting on
    /// [`AccountingdConfig::jahresabschluss_start_day`] — the same settlement an
    /// operator's `POST /api/v1/jahresabschluss/{malo}` performs, through the
    /// same code, so the two cannot disagree about the postings, the refund or
    /// the event.
    ///
    /// Opt-in because the settlement **moves money**: a year that overpaid is
    /// refunded by pain.001 the moment it is settled, and an operator who has
    /// not yet finished billing that year would be refunding against invoices
    /// they have not issued. Turn it on once the year's billing is complete —
    /// which is what `jahresabschluss_start_day` is for.
    #[serde(default)]
    pub jahresabschluss_auto_enabled: bool,

    /// Day of the year from which the previous year may be settled, as
    /// `MM-DD`. Default `"02-01"`.
    ///
    /// § 40c Abs. 2 EnWG gives the supplier six weeks after the end of the
    /// abzurechnender Zeitraum to render the bill, so settling on 1 January
    /// would settle a year whose December invoices do not exist yet — and pay
    /// out a refund the December bill would have consumed. February is the
    /// earliest defensible default; an operator whose billing runs later moves
    /// it later.
    pub jahresabschluss_start_day: Option<String>,

    /// Enable automatic Mahnwesen escalation.
    ///
    /// When `true`, the background dunning worker runs daily and automatically:
    /// - Creates Mahnstufe 1 for accounts overdue by > `dunning_grace_days`
    /// - Escalates Mahnstufe 1 → 2 → 3 when prior Mahnungen are unresolved
    ///
    /// Default: `false` (opt-in, safe for new deployments).
    /// Requires `dunning_grace_days` to be set for correct timing.
    #[serde(default)]
    pub dunning_auto_enabled: bool,

    /// Calendar days between the debtor's pre-notification and the collection
    /// date. Default: **14**.
    ///
    /// The EPC SDD Core Rulebook requires the creditor to notify the debtor at
    /// least **14 calendar days** before the due date, unless a shorter period is
    /// agreed in the contract. Not to be confused with the bank submission lead
    /// time, which is a separate deadline owed to a different party.
    ///
    /// `de.mako.accounting.payment.due` — the event the ERP turns into the debtor's
    /// pre-notification — is emitted this many days ahead of the collection.
    pub sepa_pre_notification_days: Option<i64>,

    /// EEG Einspeisevergütung payout configuration.
    ///
    /// Controls SCT Inst behaviour and bank adapter integration.
    /// See [`EegConfig`] for full documentation.
    #[serde(default)]
    pub eeg: EegConfig,

    /// MCP server authentication. Supports API-key, OIDC, or dev mode.
    /// See `[mcp]` section in TOML — e.g. `api_key = "env:ACCOUNTINGD_MCP_API_KEY"`.
    #[serde(default)]
    pub mcp: mako_service::mcp_auth::McpAuthConfig,

    /// OIDC token verification for the financial REST API. Without it every
    /// request is admitted with synthetic dev-admin claims, which is a posture
    /// [`Self::check_auth_posture`] refuses to start in.
    pub oidc: Option<mako_service::oidc::OidcConfig>,

    /// Start without HTTP token verification and without inbound webhook
    /// signing (dev/test only).
    ///
    /// Both doors into this daemon lead to the ledger and to personal data, so
    /// the posture has to be asked for by name.
    #[serde(default)]
    pub allow_insecure_no_auth: bool,
}

/// The refusal every SEPA message gives when `creditor_name` is not set.
pub const CREDITOR_NAME_FEHLT: &str = "creditor_name is not configured — a SEPA message names \
     the Lieferant by its legal name; set creditor_name in accountingd.toml";

/// The refusal an EEG receipt gives when `[eeg] nb_mp_id` is not set.
pub const EEG_NB_FEHLT: &str = "[eeg] nb_mp_id is not configured — an EEG payout is owed by the \
     Netzbetreiber (§ 19 Abs. 1 EEG 2023), so its plant accounts are kept under the \
     Netzbetreiber's MP-ID; set [eeg] nb_mp_id in accountingd.toml";

/// The refusal an EEG payout gives when `[eeg] debtor_iban` or `debtor_name` is not set.
pub const EEG_DEBTOR_FEHLT: &str = "[eeg] debtor_iban and [eeg] debtor_name must both be set — \
     the EEG pain.001 debits the Netzbetreiber's account in the Netzbetreiber's name";

impl EegConfig {
    /// The configured Netzbetreiber MP-ID, `None` when absent or blank.
    #[must_use]
    pub fn nb_mp_id(&self) -> Option<&str> {
        self.nb_mp_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
    }

    /// The configured debtor name, `None` when absent or blank.
    #[must_use]
    pub fn debtor_name(&self) -> Option<&str> {
        self.debtor_name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
    }
}

impl AccountingdConfig {
    /// The configured creditor name, `None` when absent or blank.
    #[must_use]
    pub fn creditor_name(&self) -> Option<&str> {
        self.creditor_name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
    }

    /// The three `dunning_fee_stufe{1,2,3}_ct`, each with its setting's name;
    /// a missing or negative one is `None`.
    #[must_use]
    pub fn mahngebuehren(&self) -> [(&'static str, Option<i64>); 3] {
        let gesetzt = |v: Option<i64>| v.filter(|&ct| ct >= 0);
        [
            ("dunning_fee_stufe1_ct", gesetzt(self.dunning_fee_stufe1_ct)),
            ("dunning_fee_stufe2_ct", gesetzt(self.dunning_fee_stufe2_ct)),
            ("dunning_fee_stufe3_ct", gesetzt(self.dunning_fee_stufe3_ct)),
        ]
    }

    /// The three `dunning_zahlungsfrist_stufe{1,2,3}_tage`, each with its
    /// setting's name; a missing or zero one is `None`.
    #[must_use]
    pub fn zahlungsfristen(&self) -> [(&'static str, Option<u16>); 3] {
        let gesetzt = |v: Option<u16>| v.filter(|&d| d > 0);
        [
            (
                "dunning_zahlungsfrist_stufe1_tage",
                gesetzt(self.dunning_zahlungsfrist_stufe1_tage),
            ),
            (
                "dunning_zahlungsfrist_stufe2_tage",
                gesetzt(self.dunning_zahlungsfrist_stufe2_tage),
            ),
            (
                "dunning_zahlungsfrist_stufe3_tage",
                gesetzt(self.dunning_zahlungsfrist_stufe3_tage),
            ),
        ]
    }

    /// Report each missing or invalid credential at its own configuration key.
    pub(crate) fn auth_findings(&self) -> Vec<mako_service::Befund> {
        use mako_service::findings::{Befund, Bereich};
        use secrecy::ExposeSecret as _;
        let mut findings = Vec::new();
        let mut block = |path: &str, message: &str| {
            findings.push(Befund::blockiert(path, message).bereich(Bereich::Zugriff));
        };
        if !self.allow_insecure_no_auth && self.oidc.is_none() {
            block(
                "oidc",
                "Configure [oidc] to protect SEPA mandates, IBANs, Kontokorrent history, pain.001 payouts and Art. 17 DSGVO erasure.",
            );
        }
        let inbound = self
            .inbound_webhook_secret
            .as_ref()
            .map(|s| s.expose_secret());
        match inbound {
            None if !self.allow_insecure_no_auth => block(
                "inbound_webhook_secret",
                "Set inbound_webhook_secret to authenticate each ledger entry on POST /webhook.",
            ),
            Some(key)
                if key.trim().is_empty() || mako_service::webhook::signing_key(key).is_err() =>
            {
                block(
                    "inbound_webhook_secret",
                    "Invalid webhook verification key.",
                );
            }
            _ => {}
        }
        if let Some(secret) = &self.erp_hmac_secret {
            match mako_service::webhook::SigningKeys::new(secret.expose_secret(), None) {
                Err(_) => block("erp_hmac_secret", "Invalid ERP signing key."),
                Ok(keys) if inbound.is_some_and(|key| matches!(keys.contains(key), Ok(true))) => {
                    block(
                        "erp_hmac_secret",
                        "Use a different signing key from inbound_webhook_secret.",
                    );
                }
                Ok(_) => {}
            }
        } else if self.erp_webhook_url.is_some() {
            block(
                "erp_hmac_secret",
                "Set erp_hmac_secret to sign deliveries to erp_webhook_url.",
            );
        }
        findings
    }

    /// Check the credentials used by the REST and webhook endpoints.
    ///
    /// # Errors
    /// Reports all blocking authentication findings.
    #[must_use = "authentication failures must stop startup"]
    pub fn check_auth_posture(&self) -> anyhow::Result<()> {
        mako_service::findings::als_ergebnis(self.auth_findings())?;
        Ok(())
    }
}

impl mako_service::ServiceConfig for AccountingdConfig {
    fn database(&self) -> Option<&mako_service::config::DatabaseConfig> {
        Some(&self.database)
    }
    fn bind_addr(&self) -> String {
        self.http.addr.clone()
    }
    fn oidc(&self) -> Option<&mako_service::oidc::OidcConfig> {
        self.oidc.as_ref()
    }
}

fn default_http() -> mako_service::config::HttpConfig {
    mako_service::config::HttpConfig::on_port(9380)
}
