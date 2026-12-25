//! Whether a party holds a Marktrolle for an object on a day, as marktd
//! records it — the authority check before a received Stammdatenänderung is
//! applied.
//!
//! The object is placed at its Marktlokationen: a Marktlokation (and its
//! Lokationsbündel) is its own, a Mess-, Technische, Steuerbare Lokation or
//! Tranche names its own in `malo_id`, and every object reaches the ones the
//! Lokationszuordnung graph joins to it that day. Each role is then read
//! where marktd records it:
//!
//! | Role | Recorded in |
//! |---|---|
//! | `NB` | a network contract valid that day, `malo_grid`, `versorgungsstatus`, a Netzlokation's own `nb_mp_id` |
//! | `LF` | an `lf_zuordnung` running that day, the Netznutzer of a network contract valid that day |
//! | `MSB` | `melo_msb_zuordnungen` valid that day of the Messlokation or of one its Marktlokationen hold, `versorgungsstatus` |

use mako_markt::error::MdmError;
use time::Date;

/// Whether `sender` holds `rolle` (`NB`, `LF` or `MSB`) for the object
/// `objekt` / `object_id` on `day`. Any other role is never recorded, so it
/// is never held.
///
/// # Errors
///
/// [`MdmError::Internal`] on a SQL failure.
pub async fn ist_zustaendig_tx(
    conn: &mut sqlx::PgConnection,
    tenant: &str,
    objekt: &str,
    object_id: &str,
    rolle: &str,
    sender: &str,
    day: Date,
) -> Result<bool, MdmError> {
    sqlx::query_scalar(
        r"WITH malos AS (
              SELECT $3::text AS malo_id
              WHERE $2 IN ('MARKTLOKATION', 'LOKATIONSBUENDEL', 'PAKET_ID')
              UNION SELECT malo_id FROM melo WHERE $2 = 'MESSLOKATION' AND melo_id = $3
              UNION SELECT malo_id FROM technische_ressourcen
                    WHERE $2 = 'TECHNISCHE_RESSOURCE' AND tenant = $1 AND tr_id = $3
              UNION SELECT malo_id FROM steuerbare_ressourcen
                    WHERE $2 = 'STEUERBARE_RESSOURCE' AND tenant = $1 AND sr_id = $3
              UNION SELECT malo_id FROM tranche
                    WHERE $2 = 'TRANCHE' AND tenant = $1 AND tranche_id = $3
              UNION SELECT CASE WHEN von_typ = 'MALO' THEN von_id ELSE nach_id END
                    FROM lokationszuordnungen
                    WHERE tenant = $1
                      AND (von_id = $3 AND nach_typ = 'MALO' OR nach_id = $3 AND von_typ = 'MALO')
                      AND (valid_from IS NULL OR valid_from <= $6)
                      AND (valid_to IS NULL OR valid_to > $6)
          ), melos AS (
              SELECT $3::text AS melo_id WHERE $2 = 'MESSLOKATION'
              UNION SELECT melo_id FROM melo WHERE malo_id IN (SELECT malo_id FROM malos)
              UNION SELECT CASE WHEN von_typ = 'MELO' THEN von_id ELSE nach_id END
                    FROM lokationszuordnungen
                    WHERE tenant = $1
                      AND (von_typ = 'MELO' AND nach_id IN (SELECT malo_id FROM malos)
                        OR nach_typ = 'MELO' AND von_id IN (SELECT malo_id FROM malos))
                      AND (valid_from IS NULL OR valid_from <= $6)
                      AND (valid_to IS NULL OR valid_to > $6)
          )
          SELECT CASE $4
            WHEN 'NB' THEN EXISTS (
                SELECT 1 FROM nb_contracts
                WHERE tenant = $1 AND malo_id IN (SELECT malo_id FROM malos) AND nb_mp_id = $5
                  AND valid_from <= $6 AND (valid_to IS NULL OR valid_to > $6)
                UNION ALL SELECT 1 FROM malo_grid
                WHERE tenant = $1 AND malo_id IN (SELECT malo_id FROM malos) AND nb_mp_id = $5
                UNION ALL SELECT 1 FROM versorgungsstatus
                WHERE tenant = $1 AND malo_id IN (SELECT malo_id FROM malos) AND nb_mp_id = $5
                UNION ALL SELECT 1 FROM nelo
                WHERE $2 = 'NETZLOKATION' AND tenant = $1 AND nelo_id = $3 AND nb_mp_id = $5)
            WHEN 'LF' THEN EXISTS (
                SELECT 1 FROM lf_zuordnung
                WHERE tenant = $1 AND malo_id IN (SELECT malo_id FROM malos) AND lf_mp_id = $5
                  AND status <> 'Abgeloest'
                  AND (zuordnungsbeginn IS NULL OR zuordnungsbeginn <= $6)
                  AND (zuordnungsende IS NULL OR zuordnungsende > $6)
                UNION ALL SELECT 1 FROM nb_contracts
                WHERE tenant = $1 AND malo_id IN (SELECT malo_id FROM malos)
                  AND netznutzer_mp_id = $5
                  AND valid_from <= $6 AND (valid_to IS NULL OR valid_to > $6))
            WHEN 'MSB' THEN EXISTS (
                SELECT 1 FROM melo_msb_zuordnungen
                WHERE tenant = $1 AND melo_id IN (SELECT melo_id FROM melos) AND msb_mp_id = $5
                  AND valid_from <= $6 AND (valid_to IS NULL OR valid_to > $6)
                UNION ALL SELECT 1 FROM versorgungsstatus
                WHERE tenant = $1 AND malo_id IN (SELECT malo_id FROM malos) AND msb_mp_id = $5)
            ELSE false
          END",
    )
    .bind(tenant)
    .bind(objekt)
    .bind(object_id)
    .bind(rolle)
    .bind(sender)
    .bind(day)
    .fetch_one(&mut *conn)
    .await
    .map_err(|e| MdmError::Internal(e.to_string()))
}
