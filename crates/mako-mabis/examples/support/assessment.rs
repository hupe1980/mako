use mako_engine::types::{MessageRef, Pruefidentifikator};

/// Reviewed IFTSTA for the example's received January series (IFTSTA AHB 2.1 ch. 5.1 and 5.3).
pub(super) fn assessment(
    version: domain::SzrVersion,
    pid: u32,
    tree: &str,
    code: &str,
    document: &str,
) -> domain::BillingCommand {
    let role = if tree == "E_0064" { "BKV" } else { "NB" };
    let category = "Z03";
    let result = if code == "A02" { "Z08" } else { "Z07" };
    let at = "20260210120000+00";
    let respondent = "9900000000003";
    let issuer = "9900357000004";
    let wire = format!(
        "UNH+{document}+IFTSTA:D:18A:UN:2.1'BGM+Z03+{document}'DTM+137:202602101300?+00:303'NAD+MR+{issuer}::293'NAD+MS+{respondent}::293'EQD+Z01+1'RFF+Z13:{pid}'RFF+AUU:{}'LOC+172+DE0001111222233334444555566667777'DTM+492:202601:610'DTM+334:20260210120000?+00:304'STS+{category}+{result}+{code}:{tree}'UNT+13+{document}'",
        version.as_str().replace('+', "?+")
    );
    domain::BillingCommand::AssessVersion {
        role: role.into(),
        axis: None,
        assessment: Box::new(domain::SeriesAssessment {
            pid: Pruefidentifikator::new(pid).unwrap(),
            version,
            at: at.into(),
            status: domain::AdditionalStatus {
                category: category.into(),
                result: result.into(),
                tree: tree.into(),
                code: code.into(),
            },
        }),
        wire: Some(Box::new(mako_engine::payload::InvoicPayload {
            sender: respondent.into(),
            receiver: issuer.into(),
            nachricht: wire,
        })),
        message_ref: MessageRef::new(document),
    }
}
