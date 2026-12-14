//! MP-ID registry — maps BDEW Marktrollen to their operator MP-IDs for this instance.
//!
//! ## Allgemeine Festlegungen Kap. 2.13 — Marktpartneridentifikation
//!
//! Per the BDEW EDI@Energy General Provisions (Kap. 2.13, V6.1d 01.04.2026):
//!
//! > "Marktteilnehmer benötigen für jede Marktrolle eine gesonderte Codenummer."
//! > "Identifiziert sich ein Marktteilnehmer über MP-ID und ist er in beiden
//! > Branchen tätig, so muss er je Energieart und Marktrolle verschiedene
//! > MP-ID nutzen."
//!
//! So every `[[party]]` entry covers exactly **one Sparte** — mixing Strom roles
//! (`NB`, `LF`, `MSB`, …) with Gas roles (`GNB`, `LFG`, `GMSB`, …) is refused at
//! startup — and a company acting as both `NB` and `MSB` has two entries with
//! different MP-IDs. The Sparte-neutral `RB` may sit beside either.
//!
//! ## NAD agency code
//!
//! Derived from the MP-ID unless `agency` overrides it, by
//! `edi_energy::AgencyCode::for_mp_id` — the derivation that renders the NAD:
//! `99…` → `293` (BDEW), `98…` → `332` (DVGW), any other 13 digits → `9` (GS1),
//! and no code for anything else. The MIGs list exactly `9`, `293` and `332` on
//! a NAD (UTILMD MIG Strom S2.2 S. 32–33, UTILMD MIG Gas G1.2 S. 17–18) and none
//! for an EIC, which is not an MP-ID (BDEW-AWH Identifikatoren V1.2 Kap. 1 and
//! Kap. 2.1, S. 4) and is refused as a `[[party]] mp_id`.
//! An `agency` override outside that list is refused. Prefixes: BDEW-AWH
//! Identifikatoren V1.2 Kap. 2.2, S. 4–5.
//!
//! A role may be declared by its BDEW sub-qualifier (`ANB`, `VNB` for a
//! Netzbetreiber Strom; `GNB`, `LFG`, `GMSB`, `FNB` for Gas). Lookups resolve
//! through the canonical role **within the same Sparte**, so a party declared
//! `VNB` answers a request for `NB` while a Gas `GNB` never does.
//!
//! `MGV`, `DP`, `EIV`, `KN` and `RB` are accepted and stored but have no PID
//! routing, so they never appear in [`MpIdRegistry::deployment_role_strings`].
//! Configuration examples: `site/content/docs/services/makod.md`.
//!
//! ## Key properties
//!
//! - **AS4 loopback detection** — [`is_own_mp_id`] returns `true` for any MP-ID
//!   that belongs to this operator, enabling in-process delivery for combined-role
//!   workflows (NB→MSB, GNB→gMSB) regardless of which MP-ID each role uses.
//! - **EDIFACT sender selection** — [`sender_mp_id_for_orders_pid`] returns the
//!   sender MP-ID for ORDERS messages from a static PID → role table.
//! - **Deployment role derivation** — [`deployment_role_strings`] normalises the
//!   `[[party]]` roles into the strings `parse_deployment_roles` accepts, so
//!   the engine's PID-registration roles and `--marktrollen` are derived.
//!
//! [`is_own_mp_id`]: MpIdRegistry::is_own_mp_id
//! [`sender_mp_id_for_orders_pid`]: MpIdRegistry::sender_mp_id_for_orders_pid
//! [`deployment_role_strings`]: MpIdRegistry::deployment_role_strings

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use crate::config::PartyConfig;

// ── Role table ────────────────────────────────────────────────────────────────

/// Sparte (energy sector) classification of a BDEW Marktrolle.
///
/// Source: BDEW Rollenmodell V2.2 (08.01.2026).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RoleSparte {
    /// Role belongs to the electricity sector only.
    Strom,
    /// Role belongs to the gas sector only.
    Gas,
    /// Role is valid in both sectors (e.g. `RB` — Registerbetreiber).
    Both,
}

/// Metadata for a single BDEW Marktrolle entry in `ROLE_TABLE`.
struct RoleEntry {
    /// Normalised uppercase abbreviation (used in `[[party]]` config).
    abbrev: &'static str,
    /// Energy sector.
    sparte: RoleSparte,
    /// Canonical string for `parse_deployment_roles`.
    ///
    /// `None` = role has no active PID routing in the current engine version;
    /// accepted at startup but excluded from `deployment_role_strings()`.
    ///
    /// Some roles canonicalise to a different string (e.g. `GNB` → `"NB"`)
    /// because the engine uses one `Marktrolle` for both Strom and Gas sectors.
    engine_canonical: Option<&'static str>,
}

/// Authoritative BDEW role table — single source of truth.
///
/// Role validation, the Sparte checks and `deployment_role_strings` all
/// derive from this table.
///
/// Source: BDEW Rollenmodell V2.2 (08.01.2026) — only roles with
/// `Marktkommunikation: zur Verwendung freigegeben`, plus EDIFACT AHB
/// sub-qualifiers (`GNB`, `LFG`, `GMSB`, `ANB`, `VNB`, `NMSB`, `AMSB`, `FNB`)
/// which appear in NAD fields and are accepted in `[[party]]` config.
static ROLE_TABLE: &[RoleEntry] = &[
    // ── Strom ──────────────────────────────────────────────────────────────
    RoleEntry {
        abbrev: "NB",
        sparte: RoleSparte::Strom,
        engine_canonical: Some("NB"),
    },
    RoleEntry {
        abbrev: "LF",
        sparte: RoleSparte::Strom,
        engine_canonical: Some("LF"),
    },
    RoleEntry {
        abbrev: "MSB",
        sparte: RoleSparte::Strom,
        engine_canonical: Some("MSB"),
    },
    RoleEntry {
        abbrev: "ANB",
        sparte: RoleSparte::Strom,
        engine_canonical: Some("NB"),
    }, // Anschlussnehmer-NB → Nb
    RoleEntry {
        abbrev: "VNB",
        sparte: RoleSparte::Strom,
        engine_canonical: Some("NB"),
    }, // Verteilnetzbetreiber → Nb
    RoleEntry {
        abbrev: "NMSB",
        sparte: RoleSparte::Strom,
        engine_canonical: Some("NMSB"),
    },
    RoleEntry {
        abbrev: "AMSB",
        sparte: RoleSparte::Strom,
        engine_canonical: Some("AMSB"),
    },
    RoleEntry {
        abbrev: "TK",
        sparte: RoleSparte::Gas,
        engine_canonical: Some("TK"),
    },
    RoleEntry {
        abbrev: "BKV",
        sparte: RoleSparte::Strom,
        engine_canonical: Some("BKV"),
    },
    RoleEntry {
        abbrev: "UNB",
        sparte: RoleSparte::Strom,
        engine_canonical: Some("UNB"),
    },
    RoleEntry {
        abbrev: "BIKO",
        sparte: RoleSparte::Strom,
        engine_canonical: Some("BIKO"),
    },
    RoleEntry {
        abbrev: "DP",
        sparte: RoleSparte::Strom,
        engine_canonical: None,
    }, // Data Provider — no PID routing yet
    RoleEntry {
        abbrev: "EIV",
        sparte: RoleSparte::Strom,
        engine_canonical: Some("EIV"),
    }, // Einsatzverantwortlicher — Redispatch 2.0 (`eiv-strom`)
    RoleEntry {
        abbrev: "BTR",
        sparte: RoleSparte::Strom,
        engine_canonical: None,
    }, // Betreiber der technischen Ressource — Redispatch 2.0, no workflow yet
    RoleEntry {
        abbrev: "ESA",
        sparte: RoleSparte::Strom,
        engine_canonical: Some("ESA"),
    }, // Energieserviceanbieter (PARTIN 37006) — WiM Teil 2 Kap. 4
    // ── Gas ────────────────────────────────────────────────────────────────
    RoleEntry {
        abbrev: "GNB",
        sparte: RoleSparte::Gas,
        engine_canonical: Some("NB"),
    }, // Gasnetzbetreiber → Nb
    RoleEntry {
        abbrev: "LFG",
        sparte: RoleSparte::Gas,
        engine_canonical: Some("LF"),
    }, // Lieferant Gas → Lf
    RoleEntry {
        abbrev: "GMSB",
        sparte: RoleSparte::Gas,
        engine_canonical: Some("MSB"),
    }, // grundzust. MSB Gas → Msb
    RoleEntry {
        abbrev: "MGV",
        sparte: RoleSparte::Gas,
        engine_canonical: None,
    }, // Marktgebietsverantwortlicher — no routing
    RoleEntry {
        abbrev: "FNB",
        sparte: RoleSparte::Gas,
        engine_canonical: Some("UNB"),
    }, // Fernleitungsnetzbetreiber (Gas TSO) → Uenb
    RoleEntry {
        abbrev: "KN",
        sparte: RoleSparte::Gas,
        engine_canonical: None,
    }, // Kapazitätsnutzer — GaBi Gas placeholder
    // ── Both spartes ────────────────────────────────────────────────────────
    RoleEntry {
        abbrev: "RB",
        sparte: RoleSparte::Both,
        engine_canonical: None,
    }, // Registerbetreiber — MaStR placeholder
];

/// Look up role metadata for the given abbreviation (must already be uppercased).
fn find_role(upper: &str) -> Option<&'static RoleEntry> {
    ROLE_TABLE.iter().find(|e| e.abbrev == upper)
}

/// A `[[party]]` role in the spelling the AHBs use for a role Bedingung: a
/// sub-qualifier names its role (`VNB`/`ANB`/`GNB` → `NB`, `LFG` → `LF`,
/// `GMSB`/`NMSB`/`AMSB` → `MSB`, `UNB`/`FNB` → `ÜNB`). `None` for an unknown
/// abbreviation.
#[must_use]
pub fn ahb_rolle(role: &str) -> Option<&'static str> {
    Some(match role.trim().to_uppercase().as_str() {
        "NB" | "VNB" | "ANB" | "GNB" => "NB",
        "LF" | "LFG" => "LF",
        "MSB" | "GMSB" | "NMSB" | "AMSB" => "MSB",
        "UNB" | "ÜNB" | "UENB" | "FNB" => "ÜNB",
        "BKV" => "BKV",
        "TK" => "TK",
        "BIKO" => "BIKO",
        "ESA" => "ESA",
        "MGV" => "MGV",
        "KN" => "KN",
        "DP" => "DP",
        "EIV" => "EIV",
        "BTR" => "BTR",
        "RB" => "RB",
        _ => return None,
    })
}

/// Returns the [`RoleSparte`] for the given role abbreviation (case-insensitive).
///
/// Returns `None` when the abbreviation is not a known BDEW Marktrolle.
/// Useful for external callers (e.g. `marktd` event routing) that need to
/// determine a role's energy sector without constructing a full registry.
#[must_use]
pub fn sparte_for_role(abbrev: &str) -> Option<RoleSparte> {
    find_role(&abbrev.to_uppercase()).map(|e| e.sparte)
}

// ── NAD agency derivation ─────────────────────────────────────────────────────

/// Derive the NAD DE3055 agency code from the MP-ID.
///
/// `edi_energy::AgencyCode::for_mp_id` is the one derivation: it is what renders
/// the NAD, so the AS4 `<eb:PartyId type=…>` taken from this registry names the
/// same issuing office as the message it carries.
///
/// Note: UNB DE0007 codes differ — `500` (BDEW), `502` (DVGW), `14` (GS1).
/// `None` for an identifier that is no MP-ID.
fn derive_agency(mp_id: &str) -> Option<&'static str> {
    edi_energy::AgencyCode::for_mp_id(mp_id).map(edi_energy::AgencyCode::as_str)
}

// ── MpIdRegistry ───────────────────────────────────────────────────────────────

/// Role → MP-ID mapping for this `makod` instance.
///
/// Built at startup from `[[party]]` entries in `makod.toml` via
/// [`MpIdRegistry::from_config`].  At least one entry is required.
#[derive(Debug, Clone)]
pub struct MpIdRegistry {
    /// Primary MP-ID (storage partition key / default sender).
    primary_mp_id: Arc<str>,
    /// NAD DE3055 agency code for the primary MP-ID.
    primary_agency: Arc<str>,
    /// All own MP-IDs — for loopback detection.
    own_mp_ids: HashSet<Arc<str>>,
    /// Normalised role (uppercase) → MP-ID.
    role_to_gln: HashMap<Box<str>, Arc<str>>,
    /// MP-ID → NAD DE3055 agency code, for the `[[party]]` entries that set one
    /// explicitly. Read through [`agency_for_mp_id`], which derives the code
    /// from the MP-ID for everything else.
    ///
    /// [`agency_for_mp_id`]: Self::agency_for_mp_id
    mp_id_to_agency: HashMap<Arc<str>, Arc<str>>,
    /// Own MP-ID → [`RoleSparte`] of the `[[party]]` entry.
    ///
    /// Every `[[party]]` covers exactly one Sparte (Allgemeine Festlegungen Kap. 2.13, enforced in
    /// [`from_config`]), so this is the authoritative Sparte of any interchange
    /// addressed to one of our own MP-IDs — the signal used to decide the Gas-only
    /// CONTRL Empfangsbestätigung obligation (CONTRL AHB 1.0 Kap. 2.3.1).
    ///
    /// [`from_config`]: MpIdRegistry::from_config
    mp_id_to_sparte: HashMap<Arc<str>, RoleSparte>,
    /// All declared roles normalised to uppercase, deduplicated, sorted.
    ///
    /// Used by [`deployment_role_strings`] for auto-deriving engine roles.
    ///
    /// [`deployment_role_strings`]: Self::deployment_role_strings
    all_roles: Vec<Box<str>>,
}

impl MpIdRegistry {
    // ── Constructor ───────────────────────────────────────────────────────────

    /// Every finding [`Self::from_config`] refuses on, each at its
    /// `party[i]` path — all of them, not the first.
    #[must_use]
    pub fn pruefe(parties: &[PartyConfig]) -> Vec<mako_service::Befund> {
        use mako_service::findings::{Befund, Bereich};
        let ident = |pfad: String, text: String| {
            Befund::blockiert(pfad, text).bereich(Bereich::Identitaeten)
        };
        let mut out = Vec::new();
        if parties.is_empty() {
            out.push(ident(
                "party".to_owned(),
                "makod.toml requires at least one [[party]] entry.\n\
                 \n\
                 [[party]]\n\
                 mp_id     = \"<13-digit BDEW/DVGW code or GS1 GLN>\"\n\
                 roles   = [\"NB\"]  # or LF, MSB, GNB, LFG, …\n\
                 primary = true"
                    .to_owned(),
            ));
            return out;
        }

        let primary_count = parties.iter().filter(|p| p.primary).count();
        if primary_count > 1 {
            out.push(ident(
                "party".to_owned(),
                format!(
                    "at most one [[party]] entry may have `primary = true` (found {primary_count})"
                ),
            ));
        }

        let mut seen_glns: HashSet<&str> = HashSet::new();
        let mut seen_roles: HashMap<Box<str>, &str> = HashMap::new();

        for (i, party) in parties.iter().enumerate() {
            if let Err(e) = validate_mp_id(&party.mp_id) {
                out.push(ident(format!("party[{i}].mp_id"), e.to_string()));
            }

            if let Some(agency) = party.agency.as_deref()
                && edi_energy::AgencyCode::parse(agency).is_none()
            {
                out.push(
                    ident(
                        format!("party[{i}].agency"),
                        format!(
                            "agency {agency:?} is not a NAD DE 3055 code: the MIGs list `9` \
                             (GS1), `293` (BDEW) and `332` (DVGW). Omit `agency` to derive it \
                             from the MP-ID."
                        ),
                    )
                    .quelle("UTILMD MIG Strom S2.2 S. 32–33; UTILMD MIG Gas G1.2 S. 17–18"),
                );
            }

            if !seen_glns.insert(party.mp_id.as_str()) {
                out.push(ident(
                    format!("party[{i}].mp_id"),
                    format!(
                        "duplicate MP-ID {:?} — each [[party]] entry must have a unique MP-ID \
                         (BDEW issues separate Codenummern per Marktrolle; use separate \
                         entries with different MP-IDs)",
                        party.mp_id
                    ),
                ));
            }

            let mut strom_roles: Vec<&str> = Vec::new();
            let mut gas_roles: Vec<&str> = Vec::new();

            for role in &party.roles {
                let upper = role.to_uppercase();
                let entry = match validate_role(&upper) {
                    Ok(entry) => entry,
                    Err(e) => {
                        out.push(ident(
                            format!("party[{i}].roles"),
                            format!("in [[party]] mp_id = {:?}: {e}", party.mp_id),
                        ));
                        continue;
                    }
                };

                let key: Box<str> = upper.into_boxed_str();
                if let Some(prev_gln) = seen_roles.get(&key) {
                    out.push(ident(
                        format!("party[{i}].roles"),
                        format!(
                            "role {role:?} is claimed by {prev_gln:?} and {:?} — \
                             each Marktrolle must belong to exactly one [[party]] entry",
                            party.mp_id
                        ),
                    ));
                } else {
                    seen_roles.insert(key, party.mp_id.as_str());
                }

                match entry.sparte {
                    RoleSparte::Strom => strom_roles.push(role.as_str()),
                    RoleSparte::Gas => gas_roles.push(role.as_str()),
                    RoleSparte::Both => {} // sparte-neutral; never triggers the mix check
                }
            }

            // Kap. 2.13: one MP-ID names one Marktrolle. A sub-qualifier names
            // its role (`VNB` is an `NB`), so `["NB", "VNB"]` is one role.
            let mut marktrollen: Vec<&str> =
                party.roles.iter().filter_map(|r| ahb_rolle(r)).collect();
            marktrollen.sort_unstable();
            marktrollen.dedup();
            if marktrollen.len() > 1 {
                out.push(
                    ident(
                        format!("party[{i}].roles"),
                        format!(
                            "[[party]] mp_id = {:?} names the Marktrollen {marktrollen:?}. \
                             „Marktteilnehmer benötigen für jede Marktrolle Marktfunktion im \
                             Strom- bzw. Gasmarkt eine gesonderte Codenummer\" (Allgemeine \
                             Festlegungen V6.1d Kap. 2.13) — give each role its own [[party]] \
                             entry.",
                            party.mp_id,
                        ),
                    )
                    .quelle("Allgemeine Festlegungen V6.1d, Kap. 2.13"),
                );
            }

            // Kap. 2.13: a single [[party]] entry must not mix Strom and Gas roles.
            if !strom_roles.is_empty() && !gas_roles.is_empty() {
                out.push(
                    ident(
                        format!("party[{i}].roles"),
                        format!(
                            "[[party]] mp_id = {:?} mixes Strom roles {strom_roles:?} with Gas \
                             roles {gas_roles:?}.\n\
                             Per Allgemeine Festlegungen V6.1d Kap. 2.13, each Marktrolle \
                             requires a separate MP-ID, and an operator identifying itself \
                             by GLN and active in both sectors must use a different GLN per \
                             energy type and role. Use separate \
                             [[party]] entries — one for Strom (BDEW code, 99…) and one for \
                             Gas (DVGW code, 98…).",
                            party.mp_id,
                        ),
                    )
                    .quelle("Allgemeine Festlegungen V6.1d, Kap. 2.13"),
                );
            }
        }
        out
    }

    /// Build from `[[party]]` config entries.
    ///
    /// # Errors
    ///
    /// Returns an error when:
    ///
    /// - `parties` is empty.
    /// - An MP-ID is not a 13-digit BDEW-/DVGW-Codenummer or GLN (an EIC is
    ///   not an MP-ID).
    /// - Two entries share the same MP-ID (each Marktrolle requires its own code).
    /// - A role appears in more than one entry.
    /// - An entry names more than one Marktrolle (Allgemeine Festlegungen Kap. 2.13).
    /// - More than one entry has `primary = true`.
    /// - A role string is not a known BDEW Marktrolle.
    /// - A single entry mixes Strom roles with Gas roles (Allgemeine Festlegungen Kap. 2.13).
    /// - An `agency` override is not on the MIGs' NAD DE 3055 code list.
    ///
    /// # Primary selection
    ///
    /// The first entry with `primary = true` is used as the storage partition
    /// key and default sender MP-ID.  When no entry carries `primary = true`,
    /// the first entry in document order is used.
    pub fn from_config(parties: &[PartyConfig]) -> anyhow::Result<Self> {
        let befunde = Self::pruefe(parties);
        if !befunde.is_empty() {
            anyhow::bail!(
                "{}",
                befunde
                    .iter()
                    .map(|b| b.text.as_str())
                    .collect::<Vec<_>>()
                    .join("\n")
            );
        }

        // ── Build the registry ────────────────────────────────────────────────
        let primary = parties
            .iter()
            .find(|p| p.primary)
            .or_else(|| parties.first())
            .expect("non-empty — checked above");

        let primary_mp_id: Arc<str> = primary.mp_id.as_str().into();
        let primary_agency: Arc<str> = primary
            .agency
            .as_deref()
            .or_else(|| derive_agency(&primary.mp_id))
            .expect("a validated MP-ID has an agency")
            .into();

        let mut own_mp_ids: HashSet<Arc<str>> = HashSet::new();
        let mut role_to_gln: HashMap<Box<str>, Arc<str>> = HashMap::new();
        let mut mp_id_to_agency: HashMap<Arc<str>, Arc<str>> = HashMap::new();
        let mut mp_id_to_sparte: HashMap<Arc<str>, RoleSparte> = HashMap::new();
        let mut all_roles: Vec<Box<str>> = Vec::new();

        for party in parties {
            let mp_id_arc: Arc<str> = party.mp_id.as_str().into();
            let agency: Arc<str> = party
                .agency
                .as_deref()
                .or_else(|| derive_agency(&party.mp_id))
                .expect("a validated MP-ID has an agency")
                .into();
            own_mp_ids.insert(Arc::clone(&mp_id_arc));
            mp_id_to_agency.insert(Arc::clone(&mp_id_arc), agency);

            // Aggregate the party's Sparte from its roles. Kap. 2.13 (enforced above)
            // guarantees a party never mixes Strom and Gas roles, so the first
            // sector-specific role decides; a party with only sparte-neutral roles
            // (e.g. RB) is `Both`.
            let party_sparte = party
                .roles
                .iter()
                .find_map(|r| match sparte_for_role(r) {
                    Some(RoleSparte::Strom) => Some(RoleSparte::Strom),
                    Some(RoleSparte::Gas) => Some(RoleSparte::Gas),
                    _ => None,
                })
                .unwrap_or(RoleSparte::Both);
            mp_id_to_sparte.insert(Arc::clone(&mp_id_arc), party_sparte);

            for role in &party.roles {
                let key: Box<str> = role.to_uppercase().into_boxed_str();
                all_roles.push(key.clone());
                role_to_gln.insert(key, Arc::clone(&mp_id_arc));
            }
        }
        all_roles.sort_unstable();
        all_roles.dedup();

        Ok(Self {
            primary_mp_id,
            primary_agency,
            own_mp_ids,
            role_to_gln,
            mp_id_to_agency,
            mp_id_to_sparte,
            all_roles,
        })
    }

    // ── Queries ───────────────────────────────────────────────────────────────

    /// Returns the primary MP-ID (storage partition key / default sender).
    #[must_use]
    pub fn primary_mp_id(&self) -> &str {
        &self.primary_mp_id
    }

    /// Returns the NAD DE3055 agency code for the primary MP-ID.
    ///
    /// Auto-derived from the MP-ID when not set explicitly in config, by
    /// `edi_energy::AgencyCode::for_mp_id`: `99…` → `"293"` (BDEW), `98…` →
    /// `"332"` (DVGW), other 13-digit → `"9"` (GS1), anything else → `"293"`.
    #[must_use]
    pub fn primary_agency(&self) -> &str {
        &self.primary_agency
    }

    /// Returns the [`RoleSparte`] of one of our own MP-IDs.
    ///
    /// Because every `[[party]]` entry covers exactly one Sparte (Allgemeine Festlegungen Kap. 2.13),
    /// the Sparte of an inbound interchange is authoritatively the Sparte of the
    /// own MP-ID it is addressed to (UNB DE0010 receiver). This is the primary
    /// signal for the Gas-only CONTRL Empfangsbestätigung obligation — far more
    /// reliable than PID heuristics, since INVOIC/ORDERS/MSCONS release codes
    /// carry no Sparte prefix and the NAD DE3055 agency code (293 BDEW) is shared
    /// across both sectors in modern MaKo.
    ///
    /// Returns `None` when `mp_id` is not one of our own configured parties, and
    /// [`RoleSparte::Both`] for a sparte-neutral party (only `RB`-type roles).
    #[must_use]
    pub fn sparte_of(&self, mp_id: &str) -> Option<RoleSparte> {
        self.mp_id_to_sparte.get(mp_id).copied()
    }

    /// Returns the MP-ID for the given BDEW Marktrolle (case-insensitive).
    ///
    /// Resolution is **exact first, then canonical within the same Sparte**.
    /// BDEW sub-qualifiers name the same Marktrolle at finer granularity —
    /// `ANB` and `VNB` are both Netzbetreiber Strom — and `[[party]]` accepts
    /// them, so a caller asking for `"NB"` must find a party that declared
    /// `"VNB"`.
    ///
    /// The Sparte guard is what keeps the widening safe: `GNB` also
    /// canonicalises to `NB`, but it is a Gas role with its own DVGW code, so a
    /// request for the Strom `"NB"` never resolves to it.
    ///
    /// Returns `None` when no entry declares the role, and — with a warning —
    /// when two entries canonicalise to it with different MP-IDs, since
    /// guessing between them is how a wrong sender reaches the wire.
    #[must_use]
    pub fn mp_id_for_role(&self, role: &str) -> Option<&str> {
        let upper = role.to_uppercase();
        if let Some(exact) = self.role_to_gln.get(upper.as_str()) {
            return Some(exact.as_ref());
        }

        let want = find_role(&upper)?;
        let canonical = want.engine_canonical?;

        let mut found: Option<&str> = None;
        for (declared, mp_id) in &self.role_to_gln {
            let Some(entry) = find_role(declared) else {
                continue;
            };
            if entry.sparte != want.sparte || entry.engine_canonical != Some(canonical) {
                continue;
            }
            match found {
                None => found = Some(mp_id.as_ref()),
                Some(prev) if prev == mp_id.as_ref() => {}
                Some(prev) => {
                    tracing::warn!(
                        requested = %upper,
                        first = %prev,
                        second = %mp_id.as_ref(),
                        "two [[party]] entries resolve to Marktrolle {upper} with different \
                         MP-IDs; refusing to guess the sender. Declare the role explicitly \
                         or set \"sender\" in the payload.",
                    );
                    return None;
                }
            }
        }
        found
    }

    /// The MP-ID of the given BDEW Marktrolle, or the deployment's only MP-ID.
    ///
    /// With a single `[[party]]` that MP-ID is the only identity the deployment
    /// has. With several, any other would be a different Marktrolle's code on
    /// the wire (Allgemeine Festlegungen 6.1d Kap. 2.13), so it answers `None`.
    #[must_use]
    pub fn mp_id_for_role_or_sole(&self, role: &str) -> Option<&str> {
        self.mp_id_for_role(role).or_else(|| self.sole_mp_id())
    }

    /// A one-party registry for tests: `mp_id` is the deployment's only
    /// MP-ID, so every lookup without a declared role falls back to it.
    #[cfg(test)]
    #[must_use]
    pub fn single(mp_id: &str) -> std::sync::Arc<Self> {
        std::sync::Arc::new(
            Self::from_config(&[crate::config::PartyConfig {
                mp_id: mp_id.to_owned(),
                roles: vec!["NB".to_owned()],
                primary: true,
                agency: None,
                as4: None,
            }])
            .expect("a valid MP-ID"),
        )
    }

    /// The deployment's MP-ID when it has exactly one `[[party]]`, else `None`.
    #[must_use]
    pub fn sole_mp_id(&self) -> Option<&str> {
        (self.own_mp_ids.len() == 1).then(|| self.primary_mp_id())
    }

    /// Returns the NAD DE3055 agency code for the given Marktpartner-ID.
    ///
    /// A configured `[[party]] agency` override wins; anything else is derived
    /// from the MP-ID itself via `derive_agency`.
    ///
    /// The derivation is what makes this correct for **counterparties**, which
    /// is the main way it is called: the AS4 sender asks for the *recipient's*
    /// agency to fill `<eb:To>/<eb:PartyId type=…>` (AS4-Profil Kap. 2.3.1.1), and a
    /// counterparty is by definition absent from our own `[[party]]` list.
    /// A fixed `"293"` (BDEW Strom) fallback stamps every Gas counterparty
    /// holding a DVGW `98…` code with the BDEW party type; the receiving MSH
    /// resolves its P-Mode from those fields, so the mismatch is visible to the
    /// counterparty, not just internally.
    ///
    /// `None` for an identifier that is no MP-ID — the caller refuses it by
    /// name.
    #[must_use]
    pub fn agency_for_mp_id(&self, mp_id: &str) -> Option<&str> {
        self.mp_id_to_agency
            .get(mp_id)
            .map(Arc::as_ref)
            .or_else(|| derive_agency(mp_id))
    }

    /// The Marktrolle `mp_id` holds in this deployment, in the AHB's spelling
    /// (`LF`, `NB`, `MSB`, `ÜNB`, …) — `None` for a counterparty. An own MP-ID
    /// names exactly one, which [`Self::pruefe`] holds.
    #[must_use]
    pub fn ahb_rolle(&self, mp_id: &str) -> Option<&'static str> {
        let mut rollen = self
            .role_to_gln
            .iter()
            .filter(|(_, id)| id.as_ref() == mp_id)
            .filter_map(|(r, _)| ahb_rolle(r));
        let erste = rollen.next()?;
        rollen.all(|r| r == erste).then_some(erste)
    }

    /// Resolve each market party independently from its unique NAD MP-ID.
    #[must_use]
    pub fn partner_context(
        &self,
        msg: &edi_energy::AnyMessage,
    ) -> edi_energy::profile::PartnerContext {
        use edi_energy::profile::{PartnerContext, PartyFacts, Sparte};
        let facts = |qualifier| {
            let Some(id) = crate::adapters::message_party(msg, qualifier) else {
                return PartyFacts::default();
            };
            PartyFacts {
                role: self.ahb_rolle(id).map(str::to_owned),
                sector: match self.sparte_of(id) {
                    Some(RoleSparte::Strom) => Some(Sparte::Strom),
                    Some(RoleSparte::Gas) => Some(Sparte::Gas),
                    _ => None,
                },
            }
        };
        PartnerContext {
            sender: facts("MS"),
            receiver: facts("MR"),
            sender_msb_capacity: None,
        }
    }

    /// Returns `true` when the given MP-ID belongs to this operator.
    ///
    /// Used by the AS4 loopback path: a message addressed to an own MP-ID is
    /// delivered in-process rather than over the network.  Covers ALL own MP-IDs
    /// so loopback works even when `NB` and `MSB` have different MP-IDs on the
    /// same `makod` instance.
    #[must_use]
    pub fn is_own_mp_id(&self, mp_id: &str) -> bool {
        self.own_mp_ids.contains(mp_id)
    }

    /// Iterates over all own MP-IDs (one per `[[party]]` entry).
    pub fn own_mp_ids(&self) -> impl Iterator<Item = &str> {
        self.own_mp_ids.iter().map(Arc::as_ref)
    }

    /// All declared BDEW Marktrollen, normalised to uppercase, sorted.
    ///
    /// Used to derive `--marktrollen` when the flag is not set.
    #[must_use]
    pub fn all_roles(&self) -> &[Box<str>] {
        &self.all_roles
    }

    /// BDEW Marktrollen normalised to the canonical strings accepted by
    /// `parse_deployment_roles` and the `--marktrollen` CLI flag.
    ///
    /// Derived from `ROLE_TABLE`.  Gas sub-qualifiers map to their
    /// Strom-canonical engine role name where the engine uses one `Marktrolle`
    /// for both sectors:
    ///
    /// | Config role | Canonical | Engine `Marktrolle` |
    /// |---|---|---|
    /// | `GNB`, `ANB`, `VNB` | `NB` | `Nb` |
    /// | `LFG` | `LF` | `Lf` |
    /// | `GMSB` | `MSB` | `Msb` |
    /// | `FNB` | `UNB` | `Uenb` (Gas TSO) |
    ///
    /// Roles with `engine_canonical = None` (`MGV`, `DP`, `EIV`, `KN`, `RB`)
    /// are excluded — they have no active PID routing. `ESA` is **not** among
    /// them: it canonicalises to `ESA`, gates the WiM Teil 2 Wertebestellung
    /// workflows, and has its own `role-esa-strom` build profile.
    #[must_use]
    pub fn deployment_role_strings(&self) -> Vec<String> {
        let mut result: Vec<String> = Vec::new();
        for role in &self.all_roles {
            let Some(entry) = find_role(role) else {
                continue; // cannot happen after from_config validation
            };
            let Some(canonical) = entry.engine_canonical else {
                continue; // role has no engine deployment role
            };
            let s = canonical.to_owned();
            if !result.contains(&s) {
                result.push(s);
            }
        }
        result
    }

    // ── ORDERS sender resolution ──────────────────────────────────────────────

    /// Sender MP-ID for ORDERS messages that do not embed `"sender"`.
    ///
    /// The PID → sending-role table is taken from the Kommunikation columns of
    /// the BDEW *Anwendungsübersicht Prüfidentifikatoren* 4.0. Every ORDERS PID
    /// `makod` routes is either in it or listed as exempt with a reason, pinned
    /// by `orders_sender_coverage`.
    ///
    /// A handful of PIDs are shared between Strom and Gas and name the same
    /// Marktrolle in both — `17115`/`17117` are a Sperrauftrag from the LF in
    /// GPKE and from the LFG in the AWH Sperrprozesse Gas. Pass the emitting
    /// workflow's `sparte` and the right one is chosen; pass `None` and the two
    /// are weighed against each other.
    ///
    /// `None` when no declared role sends the PID and the deployment has more
    /// than one MP-ID: the caller refuses rather than send under another
    /// Marktrolle's code.
    #[must_use]
    pub fn sender_mp_id_for_orders_pid(
        &self,
        pid: u32,
        sparte: Option<mako_engine::types::Sparte>,
    ) -> Option<&str> {
        use mako_engine::types::Sparte;
        match pid {
            // ── Sperrung / Entsperrung (PIDs 17115–17117) ──────────────────
            // LF initiates Sperrung Strom; LFG initiates Sperrung Gas.
            17115 | 17117 => match sparte {
                Some(Sparte::Strom) => self.mp_id_for_role_or_sole("LF"),
                Some(Sparte::Gas) => self.mp_id_for_role_or_sole("LFG"),
                None => self.resolve_ambiguous(pid, "LF", "LFG"),
            },
            // NB / GNB issues Entsperrung / MSB-Beauftragung.
            17116 => match sparte {
                Some(Sparte::Strom) => self.mp_id_for_role_or_sole("NB"),
                Some(Sparte::Gas) => self.mp_id_for_role_or_sole("GNB"),
                None => self.resolve_ambiguous(pid, "NB", "GNB"),
            },

            // ── GPKE Konfigurationseinrichtung (NB → MSB, Teil 3) ───────────
            17134 | 17135 => self.mp_id_for_role_or_sole("NB"),

            // ORDERS AHB 1.1b chapters 4.9.2 and 4.10: the incoming MSB orders from the outgoing MSB.
            17001 | 17009 => {
                let strom = self
                    .mp_id_for_role("NMSB")
                    .or_else(|| self.mp_id_for_role("MSB"));
                let gas = self.mp_id_for_role("GMSB");
                match sparte {
                    Some(Sparte::Strom) => strom,
                    Some(Sparte::Gas) => gas,
                    None => match (strom, gas) {
                        (Some(a), Some(b)) if a != b => None,
                        (a, b) => a.or(b),
                    },
                }
            }
            17002..=17008 | 17010..=17011 => self.mp_id_for_role_or_sole("NB"),

            // ── Datenabruf / Reklamation (LF → NB/MSB) ─────────────────────
            17102 | 17113 => self.mp_id_for_role_or_sole("LF"),

            // ── Allokationsliste Gas (LF → NB) ──────────────────────────────
            17110 => self.mp_id_for_role_or_sole("LFG"),
            17114 => self.mp_id_for_role_or_sole("NB"),

            // ── GPKE Konfigurationsänderung (LF → NB/MSB, Teil 3) ──────────
            17120..=17133 => self.mp_id_for_role_or_sole("LF"),

            // ── GeLi Gas 2.0 Anforderung Brennwert / Zustandszahl ───────────
            // PID overview 4.0 row 37780: LF → NB, GeLi Gas — so the Gas LF.
            // This was `resolve_ambiguous(LFG, GNB)`: the GNB is the *receiver*
            // and never the sender, so a dual-fuel deployment resolved it as
            // ambiguous and fell back to the primary MP-ID.
            17103 => self.mp_id_for_role_or_sole("LFG"),

            // ── GPKE Teil 4 Geschäftsdatenanfrage vom MSB Gas ───────────────
            // PID overview 4.0 row 25560: **MSB (Gas) → NB (Strom)** — a Gas
            // Messstellenbetreiber asking a Strom Netzbetreiber. Neither LFG nor
            // GNB is the sender.
            17104 => self.mp_id_for_role_or_sole("GMSB"),

            // ── GeLi Gas Geschäftsdatenanfrage (LF → NB, Gas) ───────────────
            17101 => self.mp_id_for_role_or_sole("LFG"),

            // ── MaBiS Anforderungen (BK6-24-174) ────────────────────────────
            // Sender per the PID overview 4.0 Kommunikation columns.
            17201 | 17202 | 17210 | 17211 => self.mp_id_for_role_or_sole("LF"),
            17203 | 17204 | 17207 => self.mp_id_for_role_or_sole("BKV"),
            17205 | 17206 => self.mp_id_for_role_or_sole("NB"),
            17208 => self.mp_id_for_role_or_sole("UNB"),

            // ── Redispatch 2.0 Anforderung Ausfallarbeit (anfNB → ANB) ──────
            17209 => self.mp_id_for_role_or_sole("NB"),

            // No sending Marktrolle known: only a single-party deployment
            // has an answer that is not another role's code.
            _ => self.sole_mp_id(),
        }
    }

    // ── Private helpers ───────────────────────────────────────────────────────

    fn resolve_ambiguous(&self, pid: u32, role_a: &str, role_b: &str) -> Option<&str> {
        match (self.mp_id_for_role(role_a), self.mp_id_for_role(role_b)) {
            (Some(a), Some(b)) if a == b => Some(a),
            (Some(_), Some(_)) => {
                tracing::warn!(
                    pid,
                    role_a,
                    role_b,
                    "ORDERS sender MP-ID is ambiguous: {role_a} and {role_b} have \
                     different MP-IDs. Set \"sender\" in the ORDERS payload.",
                );
                None
            }
            (Some(a), None) => Some(a),
            (None, Some(b)) => Some(b),
            (None, None) => self.sole_mp_id(),
        }
    }
}

// ── Validation ────────────────────────────────────────────────────────────────

/// Validate an MP-ID: a BDEW-Codenummer, a DVGW-Codenummer or a GLN, all 13
/// digits (BDEW-AWH Identifikatoren V1.2 Kap. 2.1–2.2, S. 4–5). An EIC is not
/// one (Kap. 1, S. 4).
fn validate_mp_id(mp_id: &str) -> anyhow::Result<()> {
    if mp_id.len() == 13 && mp_id.bytes().all(|b| b.is_ascii_digit()) {
        return Ok(());
    }
    if mp_id.len() == 16 {
        anyhow::bail!(
            "MP-ID {mp_id:?} is a 16-character EIC, and an EIC is not an MP-ID: a market role \
             is identified by a BDEW-Codenummer, a DVGW-Codenummer or a GLN (BDEW-AWH \
             Identifikatoren V1.2 Kap. 2.1, S. 4), all 13 digits"
        );
    }
    anyhow::bail!(
        "MP-ID {mp_id:?} is not a 13-digit BDEW-/DVGW-Codenummer or GS1 GLN.\n\
         Examples: BDEW \"9900001000001\", DVGW \"9800001000001\", GS1 \"4012345000023\""
    )
}

/// Validate that `upper_role` is a known BDEW Marktrolle (already uppercased).
///
/// Returns the static [`RoleEntry`] on success, avoiding a second table lookup
/// in the caller (sparte, engine_canonical immediately available).
fn validate_role(upper_role: &str) -> anyhow::Result<&'static RoleEntry> {
    find_role(upper_role).ok_or_else(|| {
        anyhow::anyhow!(
            "unknown BDEW Marktrolle {:?}.\n\
             Strom: NB, LF, MSB, ANB, VNB, NMSB, AMSB, BKV, UNB, BIKO, DP, EIV, ESA\n\
             Gas:   GNB, LFG, GMSB, MGV, FNB, KN, TK\n\
             Both:  RB",
            upper_role,
        )
    })
}

// ── Tests ─────────────────────────────────────────────────────────────────────

#[cfg(test)]
mod role_resolution_tests {
    use super::MpIdRegistry;
    use crate::config::PartyConfig;

    fn party(mp_id: &str, roles: &[&str], primary: bool) -> PartyConfig {
        PartyConfig {
            mp_id: mp_id.to_owned(),
            roles: roles.iter().map(|r| (*r).to_owned()).collect(),
            primary,
            agency: None,
            as4: None,
        }
    }

    /// A grid operator declared with the BDEW sub-qualifier `VNB` must answer a
    /// lookup for `NB`.
    ///
    /// This was the live defect: the lookup matched only the literal string, so
    /// `mp_id_for_role("NB")` returned `None`, and the ORDERS sender fell back
    /// to the primary MP-ID — the *MSB's* code — putting the wrong Marktrolle
    /// into NAD+MS and the UNB sender (Allgemeine Festlegungen Kap. 2.13).
    #[test]
    fn a_sub_qualifier_answers_its_canonical_role() {
        let parties = vec![
            party("9900001000001", &["MSB"], true),
            party("9900001000002", &["VNB"], false),
        ];
        let reg = MpIdRegistry::from_config(&parties).expect("valid config");

        assert_eq!(reg.mp_id_for_role("NB"), Some("9900001000002"));
        assert_eq!(
            reg.sender_mp_id_for_orders_pid(17134, None),
            Some("9900001000002"),
            "GPKE Konfigurationseinrichtung is sent by the NB, not the MSB"
        );
        assert_eq!(reg.mp_id_for_role("ANB"), Some("9900001000002"));
    }

    /// `GNB` canonicalises to `NB` as well, but it is a Gas role with its own
    /// DVGW code. A Strom `NB` lookup must never resolve to it — that would put
    /// a Gas code on a Strom interchange, the Kap. 2.13 violation in the other
    /// direction.
    #[test]
    fn the_canonical_widening_does_not_cross_sparten() {
        let parties = vec![
            party("9900001000001", &["LF"], true),
            party("9800001000001", &["GNB"], false),
        ];
        let reg = MpIdRegistry::from_config(&parties).expect("valid config");

        assert_eq!(reg.mp_id_for_role("GNB"), Some("9800001000001"));
        assert_eq!(
            reg.mp_id_for_role("NB"),
            None,
            "the Gas GNB must not answer a Strom NB lookup"
        );
        assert_eq!(
            reg.mp_id_for_role("LFG"),
            None,
            "the Strom LF must not answer a Gas LFG lookup"
        );
    }

    /// An exact declaration always wins over the canonical widening.
    #[test]
    fn an_exact_role_wins() {
        let parties = vec![party("9900001000001", &["NB"], true)];
        let reg = MpIdRegistry::from_config(&parties).expect("valid config");
        assert_eq!(reg.mp_id_for_role("NB"), Some("9900001000001"));
    }

    /// Two entries canonicalising to the same role with different codes cannot
    /// be resolved. Guessing is how a wrong sender reaches the wire, so the
    /// lookup refuses and the caller falls back visibly.
    #[test]
    fn an_ambiguous_canonical_resolution_refuses() {
        let parties = vec![
            party("9900001000001", &["ANB"], true),
            party("9900001000002", &["VNB"], false),
        ];
        let reg = MpIdRegistry::from_config(&parties).expect("valid config");
        assert_eq!(reg.mp_id_for_role("NB"), None);
    }

    /// A single-party deployment answers with its only MP-ID; a multi-party
    /// one refuses, since any choice is another Marktrolle's code.
    #[test]
    fn only_a_single_party_deployment_falls_back() {
        let reg = MpIdRegistry::from_config(&[party("9900001000001", &["NB"], true)])
            .expect("valid config");
        assert_eq!(reg.mp_id_for_role_or_sole("BKV"), Some("9900001000001"));
        let reg = MpIdRegistry::from_config(&[
            party("9900001000001", &["NB"], true),
            party("9900001000002", &["LF"], false),
        ])
        .expect("valid config");
        assert_eq!(reg.mp_id_for_role_or_sole("BKV"), None);
        assert_eq!(reg.sender_mp_id_for_orders_pid(17999, None), None);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::PartyConfig;

    fn party(mp_id: &str, roles: &[&str], primary: bool) -> PartyConfig {
        PartyConfig {
            mp_id: mp_id.to_owned(),
            roles: roles.iter().map(|s| s.to_string()).collect(),
            primary,
            agency: None,
            as4: None,
        }
    }

    // ── ROLE_TABLE invariants ─────────────────────────────────────────────────

    #[test]
    fn role_table_no_duplicate_abbrevs() {
        let mut seen = std::collections::HashSet::new();
        for e in ROLE_TABLE {
            assert!(
                seen.insert(e.abbrev),
                "duplicate abbrev in ROLE_TABLE: {}",
                e.abbrev
            );
        }
    }

    #[test]
    fn sparte_for_role_is_correct() {
        assert_eq!(sparte_for_role("NB"), Some(RoleSparte::Strom));
        assert_eq!(sparte_for_role("nb"), Some(RoleSparte::Strom)); // case-insensitive
        assert_eq!(sparte_for_role("GNB"), Some(RoleSparte::Gas));
        assert_eq!(sparte_for_role("FNB"), Some(RoleSparte::Gas));
        assert_eq!(sparte_for_role("RB"), Some(RoleSparte::Both));
        assert_eq!(sparte_for_role("UNKNOWN"), None);
    }

    #[test]
    fn all_strom_roles_have_strom_sparte() {
        for r in [
            "NB", "LF", "MSB", "ANB", "VNB", "NMSB", "AMSB", "BKV", "UNB", "BIKO", "DP", "EIV",
            "ESA",
        ] {
            assert_eq!(
                sparte_for_role(r),
                Some(RoleSparte::Strom),
                "{r} should be Strom"
            );
        }
    }

    #[test]
    fn all_gas_roles_have_gas_sparte() {
        for r in ["TK", "GNB", "LFG", "GMSB", "MGV", "FNB", "KN"] {
            assert_eq!(
                sparte_for_role(r),
                Some(RoleSparte::Gas),
                "{r} should be Gas"
            );
        }
    }

    // ── from_config ───────────────────────────────────────────────────────────

    #[test]
    fn single_party_no_primary_flag() {
        let reg = MpIdRegistry::from_config(&[party("9900001000001", &["NB"], false)]).unwrap();
        assert_eq!(reg.primary_mp_id(), "9900001000001");
        assert_eq!(reg.mp_id_for_role("NB"), Some("9900001000001"));
        assert_eq!(reg.primary_agency(), "293"); // 99-prefix → BDEW
    }

    #[test]
    fn multi_party_primary_selection() {
        let parties = vec![
            party("9900001000001", &["NB"], false),
            party("9900001000002", &["LF"], true), // primary
            party("9900001000003", &["MSB"], false),
        ];
        let reg = MpIdRegistry::from_config(&parties).unwrap();
        assert_eq!(reg.primary_mp_id(), "9900001000002");
        assert_eq!(reg.mp_id_for_role("NB"), Some("9900001000001"));
        assert_eq!(reg.mp_id_for_role("LF"), Some("9900001000002"));
        assert_eq!(reg.mp_id_for_role("MSB"), Some("9900001000003"));
        assert!(reg.is_own_mp_id("9900001000001"));
        assert!(reg.is_own_mp_id("9900001000002"));
        assert!(reg.is_own_mp_id("9900001000003"));
        assert!(!reg.is_own_mp_id("9900001000099"));
    }

    #[test]
    fn mp_id_for_role_or_sole_fallback() {
        let reg = MpIdRegistry::from_config(&[party("9900001000001", &["NB"], true)]).unwrap();
        assert_eq!(reg.mp_id_for_role_or_sole("NB"), Some("9900001000001"));
        assert_eq!(reg.mp_id_for_role_or_sole("LF"), Some("9900001000001"));
    }

    #[test]
    fn case_insensitive_role_lookup() {
        let reg = MpIdRegistry::from_config(&[party("9900001000001", &["nb"], true)]).unwrap();
        assert_eq!(reg.mp_id_for_role("nb"), Some("9900001000001"));
        assert_eq!(reg.mp_id_for_role("NB"), Some("9900001000001"));
    }

    // ── Agency derivation ─────────────────────────────────────────────────────

    #[test]
    fn agency_auto_derived_from_mp_id_prefix() {
        // 99-prefix → BDEW-Codenummer Strom → NAD DE3055 = 293
        let reg = MpIdRegistry::from_config(&[party("9900001000001", &["NB"], true)]).unwrap();
        assert_eq!(reg.primary_agency(), "293");

        // 98-prefix → DVGW-Codenummer Gas → NAD DE3055 = 332
        let reg = MpIdRegistry::from_config(&[party("9800001000001", &["GNB"], true)]).unwrap();
        assert_eq!(reg.primary_agency(), "332");

        // Other 13-digit → GS1 GLN → NAD DE3055 = 9
        let reg = MpIdRegistry::from_config(&[party("4012345000023", &["LF"], true)]).unwrap();
        assert_eq!(reg.primary_agency(), "9");
    }

    #[test]
    fn agency_explicit_override() {
        let mut p = party("9900001000001", &["NB"], true);
        p.agency = Some("9".to_owned()); // force GS1 code despite 99-prefix
        let reg = MpIdRegistry::from_config(&[p]).unwrap();
        assert_eq!(reg.primary_agency(), "9");
        assert_eq!(reg.agency_for_mp_id("9900001000001"), Some("9"));
        // Unknown MP-IDs — every counterparty — derive from the prefix.
        assert_eq!(reg.agency_for_mp_id("9900001000099"), Some("293")); // BDEW Strom
    }

    /// An EIC is not an MP-ID (BDEW-AWH Identifikatoren V1.2 Kap. 1 and
    /// Kap. 2.1, S. 4), so it cannot name an own market role: a blocking
    /// finding at its path.
    #[test]
    fn an_eic_is_refused_as_an_own_mp_id() {
        let befunde = MpIdRegistry::pruefe(&[party("10XDE-EON-NETZ-C", &["NB"], true)]);
        let b = befunde
            .iter()
            .find(|b| b.pfad == "party[0].mp_id")
            .unwrap_or_else(|| panic!("no finding at party[0].mp_id: {befunde:?}"));
        assert!(b.ist_blockiert());
        assert!(b.text.contains("EIC"), "{}", b.text);
        assert!(MpIdRegistry::from_config(&[party("10XDE-EON-NETZ-C", &["NB"], true)]).is_err());
    }

    /// An override must be a code the MIGs list on a NAD.
    #[test]
    fn an_agency_override_off_the_mig_list_is_refused() {
        for unlisted in ["305", "500", "x"] {
            let mut p = party("9900001000001", &["NB"], true);
            p.agency = Some(unlisted.to_owned());
            let err = MpIdRegistry::from_config(&[p]).unwrap_err().to_string();
            assert!(err.contains("not a NAD DE 3055 code"), "{unlisted}: {err}");
        }
    }

    /// The registry's DE 3055 is `edi-energy`'s, for every identifier shape.
    ///
    /// The NAD a message carries is rendered by `edi_energy::AgencyCode::for_mp_id`,
    /// and the AS4 `<eb:PartyId type=…>` follows this registry. Two derivations
    /// would let one party be named by two issuing offices on one exchange, and
    /// a registry-only code no MIG lists on a NAD reaches the AS4 header
    /// unchecked.
    #[test]
    fn the_registry_agency_is_edi_energys() {
        let reg = MpIdRegistry::from_config(&[party("9900001000001", &["NB"], true)]).unwrap();
        for mp_id in [
            "9900001000001",
            "9812345678901",
            "4012345000023",
            "10XDE-EON-NETZ-C",
            "11XMUSTERXY----G",
        ] {
            assert_eq!(
                reg.agency_for_mp_id(mp_id),
                edi_energy::AgencyCode::for_mp_id(mp_id).map(edi_energy::AgencyCode::as_str),
                "{mp_id}",
            );
        }
        assert_eq!(reg.agency_for_mp_id("10XDE-EON-NETZ-C"), None);
    }

    /// A counterparty's agency must be derived from its own MP-ID.
    ///
    /// # Why this is a test
    ///
    /// The AS4 sender asks for the *recipient's* agency to fill
    /// `<eb:To>/<eb:PartyId type=…>` (AS4-Profil Kap. 2.3.1.1), and a counterparty is
    /// never in our own `[[party]]` list — so this method is called with an
    /// unknown MP-ID on every outbound message. Answering a fixed `"293"`
    /// (BDEW Strom) stamps every Gas counterparty holding a DVGW `98…` code with
    /// the BDEW party type. The receiving MSH resolves its P-Mode from those
    /// fields, so the mismatch is the counterparty's problem to reject, not an
    /// internal detail.
    #[test]
    fn a_counterpartys_agency_comes_from_its_own_mp_id() {
        // A Strom-only operator: no Gas party is configured anywhere.
        let reg = MpIdRegistry::from_config(&[party("9900001000001", &["NB"], true)]).unwrap();

        for (counterparty, expected, what) in [
            ("9812345678901", "332", "DVGW-Codenummer Gas"),
            ("9912345678901", "293", "BDEW-Codenummer Strom"),
            ("4012345000023", "9", "GS1 GLN"),
        ] {
            assert_eq!(
                reg.agency_for_mp_id(counterparty),
                Some(expected),
                "{counterparty} is a {what}; answering with our own default \
                 would put the wrong PartyId type on every message to them",
            );
        }
    }

    // ── deployment_role_strings ───────────────────────────────────────────────

    #[test]
    fn deployment_role_strings_normalisation() {
        // Gas sub-qualifiers map to Strom-canonical engine role names.
        let parties = vec![
            party("9800001000001", &["GNB"], false),  // GNB→NB
            party("9800001000005", &["GMSB"], false), // GMSB→MSB
            party("9800001000002", &["LFG"], false),
            party("9800001000003", &["FNB"], false), // FNB→UNB
            party("9800001000004", &["MGV"], false), // excluded (no engine role)
        ];
        let reg = MpIdRegistry::from_config(&parties).unwrap();
        let mut roles = reg.deployment_role_strings();
        roles.sort();
        assert_eq!(roles, ["LF", "MSB", "NB", "UNB"]);
    }

    #[test]
    fn deployment_role_strings_excludes_placeholder_roles() {
        let parties = vec![
            party("9900001000001", &["DP"], false),
            party("9900001000002", &["BTR"], false),
            party("9800001000001", &["KN"], false),
            party("4012345000023", &["RB"], false),
        ];
        let reg = MpIdRegistry::from_config(&parties).unwrap();
        assert!(reg.deployment_role_strings().is_empty());
    }

    /// The EIV registers the Redispatch 2.0 EIV workflows, so it canonicalises
    /// to an engine role rather than being dropped as a placeholder.
    #[test]
    fn eiv_is_an_engine_role() {
        let parties = vec![party("9900001000003", &["EIV"], true)];
        let reg = MpIdRegistry::from_config(&parties).unwrap();
        assert_eq!(reg.mp_id_for_role("EIV"), Some("9900001000003"));
        assert!(reg.deployment_role_strings().contains(&"EIV".to_owned()));
    }

    /// ESA gates real PID routing (WiM Teil 2 Kap. 4), so it canonicalises to an
    /// engine role rather than being dropped as a placeholder.
    #[test]
    fn esa_is_an_engine_role() {
        let parties = vec![party("9900001000003", &["ESA"], true)];
        let reg = MpIdRegistry::from_config(&parties).unwrap();
        assert_eq!(reg.mp_id_for_role("ESA"), Some("9900001000003"));
        assert!(reg.deployment_role_strings().contains(&"ESA".to_owned()));
    }

    // ── Known roles ───────────────────────────────────────────────────────────

    #[test]
    fn fnb_and_biko_are_known_roles() {
        let parties = vec![
            party("9900001000001", &["BIKO"], true),
            party("9800001000001", &["FNB"], false),
        ];
        let reg = MpIdRegistry::from_config(&parties).unwrap();
        assert_eq!(reg.mp_id_for_role("BIKO"), Some("9900001000001"));
        assert_eq!(reg.mp_id_for_role("FNB"), Some("9800001000001"));
        // FNB maps to UNB in engine canonical.
        assert!(reg.deployment_role_strings().contains(&"UNB".to_owned()));
    }

    #[test]
    fn dp_btr_kn_rb_are_known_but_excluded_from_engine() {
        let parties = vec![
            party("9900001000001", &["DP"], true),
            party("9900001000002", &["BTR"], false),
            party("9800001000001", &["KN"], false),
            party("4012345000023", &["RB"], false),
        ];
        let reg = MpIdRegistry::from_config(&parties).unwrap();
        assert_eq!(reg.mp_id_for_role("DP"), Some("9900001000001"));
        assert_eq!(reg.mp_id_for_role("KN"), Some("9800001000001"));
        assert_eq!(reg.mp_id_for_role("RB"), Some("4012345000023"));
        assert!(reg.deployment_role_strings().is_empty());
    }

    // ── Kap. 2.13 sparte enforcement ──────────────────────────────────────────────

    #[test]
    fn err_mixed_sparte_roles() {
        let p = party("9900001000001", &["NB", "GNB"], true);
        let err = MpIdRegistry::from_config(&[p]).unwrap_err();
        assert!(
            err.to_string().contains("Kap. 2.13"),
            "must reference Kap. 2.13: {err}"
        );
    }

    #[test]
    fn err_mixed_sparte_lf_lfg() {
        let p = party("9900001000001", &["LF", "LFG"], true);
        assert!(MpIdRegistry::from_config(&[p]).is_err());
    }

    /// RB is sparte-neutral: beside a Strom and a Gas party it trips no
    /// Sparte check.
    #[test]
    fn rb_is_sparte_neutral() {
        let r = MpIdRegistry::from_config(&[
            party("9900001000001", &["NB"], true),
            party("9800001000001", &["GNB"], false),
            party("4012345000023", &["RB"], false),
        ]);
        assert!(r.is_ok(), "NB, GNB and RB on their own codes: {r:?}");
    }

    /// One MP-ID names one Marktrolle (Allgemeine Festlegungen 6.1d Kap.
    /// 2.13): an NB and an MSB of one company hold two Codenummern.
    #[test]
    fn err_two_marktrollen_on_one_mp_id() {
        for roles in [
            &["NB", "MSB"][..],
            &["NB", "LF", "MSB"],
            &["GNB", "LFG"],
            &["NB", "RB"],
        ] {
            let err = MpIdRegistry::from_config(&[party("9900001000001", roles, true)])
                .expect_err("two Marktrollen on one MP-ID");
            assert!(err.to_string().contains("Kap. 2.13"), "{roles:?}: {err}");
        }
    }

    /// A sub-qualifier names its role, so `NB` beside `VNB` is one Marktrolle.
    #[test]
    fn a_sub_qualifier_is_the_same_marktrolle() {
        let r = MpIdRegistry::from_config(&[party("9900001000001", &["NB", "VNB"], true)]);
        assert!(r.is_ok(), "{r:?}");
    }

    #[test]
    fn separate_strom_gas_entries_ok() {
        let parties = vec![
            party("9900001000001", &["NB"], true),
            party("9900001000003", &["MSB"], false),
            party("9800001000001", &["GNB"], false),
            party("9800001000003", &["GMSB"], false),
            party("9800001000002", &["LFG"], false),
        ];
        let reg = MpIdRegistry::from_config(&parties).unwrap();
        assert_eq!(reg.mp_id_for_role("NB"), Some("9900001000001"));
        assert_eq!(reg.mp_id_for_role("GNB"), Some("9800001000001"));
        assert_eq!(reg.mp_id_for_role("LFG"), Some("9800001000002"));
    }

    #[test]
    fn sparte_of_resolves_own_mp_ids() {
        let parties = vec![
            party("9900001000001", &["NB"], true),   // Strom
            party("9800001000001", &["GNB"], false), // Gas
            party("4012345000023", &["RB"], false),  // sparte-neutral (GS1 GLN)
        ];
        let reg = MpIdRegistry::from_config(&parties).unwrap();
        assert_eq!(reg.sparte_of("9900001000001"), Some(RoleSparte::Strom));
        assert_eq!(reg.sparte_of("9800001000001"), Some(RoleSparte::Gas));
        assert_eq!(reg.sparte_of("4012345000023"), Some(RoleSparte::Both));
        // Not one of our own parties → None (falls back to message heuristic).
        assert_eq!(reg.sparte_of("9999999999999"), None);
    }

    // ── Error paths ───────────────────────────────────────────────────────────

    #[test]
    fn err_empty_parties() {
        assert!(MpIdRegistry::from_config(&[]).is_err());
    }

    #[test]
    fn err_invalid_mp_id() {
        assert!(MpIdRegistry::from_config(&[party("not-a-mp_id", &["NB"], true)]).is_err());
    }

    #[test]
    fn err_duplicate_mp_id() {
        let parties = vec![
            party("9900001000001", &["NB"], true),
            party("9900001000001", &["LF"], false),
        ];
        assert!(MpIdRegistry::from_config(&parties).is_err());
    }

    #[test]
    fn err_duplicate_role() {
        let parties = vec![
            party("9900001000001", &["LF"], true),
            party("9900001000002", &["LF"], false), // LF in both
        ];
        assert!(MpIdRegistry::from_config(&parties).is_err());
    }

    #[test]
    fn err_multiple_primaries() {
        let parties = vec![
            party("9900001000001", &["NB"], true),
            party("9900001000002", &["LF"], true),
        ];
        assert!(MpIdRegistry::from_config(&parties).is_err());
    }

    #[test]
    fn err_unknown_role() {
        assert!(MpIdRegistry::from_config(&[party("9900001000001", &["INVALID"], true)]).is_err());
    }
}

// ── ORDERS sender-table coverage ─────────────────────────────────────────────

#[cfg(test)]
mod orders_sender_coverage {
    use super::MpIdRegistry;
    use crate::config::PartyConfig;

    /// Every ORDERS Prüfidentifikator `makod` routes must have a known sending
    /// Marktrolle, or an entry here saying why the primary MP-ID is right.
    ///
    /// # Why this is a test
    ///
    /// `sender_mp_id_for_orders_pid` is a hand-maintained PID → role table with
    /// a catch-all that returns the primary MP-ID. Fourteen routed ORDERS PIDs
    /// — the whole MaBiS 17201–17211 block, the Redispatch Ausfallarbeit
    /// request, and the GeLi Gas Geschäftsdatenanfrage — fell through it. In a
    /// single-MP-ID deployment that is invisible; in the VIU configuration
    /// Allgemeine Festlegungen Kap. 2.13 mandates, where every Marktrolle has its
    /// own MP-ID, it is the wrong `NAD+MS` on the wire. That is the same defect
    /// class as the role-lookup fallback this table already had fixed once, and
    /// a table nothing reconciles against the router will drift again.
    ///
    /// The fixture gives each role a distinct MP-ID, so a fallback to the
    /// primary is detectable rather than coincidentally correct.
    const EXEMPT: &[(u32, &str)] = &[
        // "weiterer MSB" (PID overview 4.0, GPKE Teil 3) is not one of the
        // Marktrollen `[[party]]` accepts — it is a second MSB at the same
        // Lokation, not the neuer/abgebender pair `NMSB`/`AMSB` model. The
        // workflow sets `sender` explicitly rather than have the table guess.
        (
            17118,
            "sender is the weiterer MSB — set explicitly by the workflow",
        ),
        // RB HKN-R → NB. mako is the receiving NB and never the sender.
        (17301, "RB HKN-R is the sender; mako only receives this PID"),
    ];

    /// The Sparte the emitting workflow states for a shared PID.
    ///
    /// Only the Sperrprozesse PIDs are shared between GPKE and the AWH
    /// Sperrprozesse Gas; the coverage check exercises the Gas half, since the
    /// Strom half resolves to the NB/LF this fixture makes primary-adjacent.
    fn sparte_of(pid: u32) -> Option<mako_engine::types::Sparte> {
        matches!(pid, 17001 | 17009 | 17115..=17117).then_some(mako_engine::types::Sparte::Gas)
    }

    fn registry() -> MpIdRegistry {
        let party = |mp_id: &str, roles: &[&str], primary: bool| PartyConfig {
            mp_id: mp_id.to_owned(),
            roles: roles.iter().map(|s| (*s).to_owned()).collect(),
            primary,
            agency: None,
            as4: None,
        };
        MpIdRegistry::from_config(&[
            party("9900001000001", &["NB"], true),
            party("9900001000002", &["LF"], false),
            party("9900001000003", &["MSB"], false),
            party("9900001000004", &["BKV"], false),
            party("9900001000005", &["UNB"], false),
            party("9800001000001", &["GNB"], false),
            party("9800001000002", &["LFG"], false),
            party("9800001000003", &["GMSB"], false),
        ])
        .expect("a VIU registry with one MP-ID per Marktrolle")
    }

    /// The ORDERS PIDs `site/content/docs/regulatory/pid-reference.md` lists as
    /// routed, read from the document so the two cannot drift.
    fn routed_orders_pids() -> Vec<u32> {
        const REFERENCE: &str =
            include_str!("../../../../site/content/docs/regulatory/pid-reference.md");
        let mut pids: Vec<u32> = REFERENCE
            .lines()
            .filter_map(|l| l.strip_prefix("| "))
            .filter_map(|l| l.split_once(" |"))
            .filter_map(|(head, _)| head.trim().parse::<u32>().ok())
            .filter(|p| (17_000..18_000).contains(p))
            .collect();
        pids.sort_unstable();
        pids.dedup();
        assert!(
            pids.len() > 30,
            "the PID reference should list dozens of ORDERS PIDs, found {}",
            pids.len()
        );
        pids
    }

    #[test]
    fn every_routed_orders_pid_resolves_a_sending_role() {
        let reg = registry();
        let primary = reg.primary_mp_id();
        let exempt: std::collections::HashMap<u32, &str> = EXEMPT.iter().copied().collect();

        let mut fell_through = Vec::new();
        for pid in routed_orders_pids() {
            if exempt.contains_key(&pid) {
                continue;
            }
            // The NB is the primary here, so a PID whose real sender *is* the
            // NB is indistinguishable from a fallback. Those are listed in the
            // table explicitly, so check the table rather than the value.
            let sender = reg.sender_mp_id_for_orders_pid(pid, sparte_of(pid));
            if sender.is_none() || (sender == Some(primary) && !NB_SENT.contains(&pid)) {
                fell_through.push(pid);
            }
        }
        assert!(
            fell_through.is_empty(),
            "these routed ORDERS PIDs have no sending Marktrolle, so a multi-role \
             deployment refuses to render them: {fell_through:?}\n\
             Add each to sender_mp_id_for_orders_pid, or to EXEMPT with a reason."
        );
    }

    /// PIDs whose sender genuinely is the Netzbetreiber, which is the primary
    /// in the fixture above.
    const NB_SENT: &[u32] = &[
        17002, 17004, 17005, 17006, 17007, 17008, 17011,
        17114, // Anforderung der bilanzierten Menge, NB → ÜNB
        17116, // Entsperrung / MSB-Beauftragung
        17134, 17135, // GPKE Konfigurationseinrichtung
        17205, 17206, // MaBiS NB → BIKO / ÜNB
        17209, // Redispatch Anforderung Ausfallarbeit
    ];

    #[test]
    fn msbn_orders_use_the_incoming_meter_operator_in_the_requested_sector() {
        use mako_engine::types::Sparte;
        let parties = registry();
        for pid in [17001, 17009] {
            assert_eq!(
                parties.sender_mp_id_for_orders_pid(pid, Some(Sparte::Strom)),
                Some("9900001000003")
            );
            assert_eq!(
                parties.sender_mp_id_for_orders_pid(pid, Some(Sparte::Gas)),
                Some("9800001000003")
            );
            assert_eq!(parties.sender_mp_id_for_orders_pid(pid, None), None);
        }
    }

    /// The roles the table names must be roles `[[party]]` accepts, or the
    /// lookup refuses in every multi-role deployment.
    #[test]
    fn the_named_roles_resolve_in_a_viu_registry() {
        let reg = registry();
        for (pid, expected) in [
            (17201_u32, "9900001000002"), // LF
            (17203, "9900001000004"),     // BKV
            (17208, "9900001000005"),     // ÜNB
            (17101, "9800001000002"),     // LFG (Gas)
            (17205, "9900001000001"),     // NB
        ] {
            assert_eq!(
                reg.sender_mp_id_for_orders_pid(pid, sparte_of(pid)),
                Some(expected),
                "PID {pid} resolved to the wrong Marktrolle's MP-ID"
            );
        }
    }
}
