//! Integration tests of `mako-pruefung`, linked as one test binary: one module per
//! file in this directory. A crate links its dependency graph once per test
//! binary, so a file per binary multiplies link time and disk by the file count.

mod absent_inputs;
mod lf_trees;
mod mabis_trees;
mod msb_trees;
mod nb_trees;

#[test]
fn supplier_switch_answers_are_published_by_the_role_that_sends_them() {
    let inventory: Vec<_> = mako_pruefung::answer_trees().collect();
    let nb = cfg!(feature = "role-nb");
    let lf = cfg!(feature = "role-lf");
    for (enabled, pids, trees) in [
        (nb, [55002, 55078], &["E_0623"][..]),
        (nb, [55003, 55080], &["E_0622", "E_0623", "E_0624"][..]),
        (nb, [55005, 55006], &["E_0607"][..]),
        (nb, [55602, 55604], &["E_0608"][..]),
        (nb, [55603, 55605], &["E_0608"][..]),
        (lf, [55008, 55009], &["E_0609"][..]),
        (lf, [55011, 55012], &["E_0624"][..]),
        (lf, [55014, 55015], &["E_0615"][..]),
        (lf, [55017, 55018], &["E_0614"][..]),
    ] {
        for pid in pids {
            let mut rows = inventory.iter().filter(|(answer, _)| *answer == pid);
            assert_eq!(
                rows.next().map(|(_, row)| row.as_slice()),
                enabled.then_some(trees),
                "{pid}"
            );
            assert!(rows.next().is_none(), "duplicate answer {pid}");
        }
    }
}

#[test]
fn each_reply_has_one_entry_with_only_the_sending_roles_trees() {
    let inventory: Vec<_> = mako_pruefung::answer_trees().collect();
    let check = |pid, expected: &[&str]| {
        let entries: Vec<_> = inventory.iter().filter(|(p, _)| *p == pid).collect();
        assert_eq!(entries.len(), usize::from(!expected.is_empty()), "{pid}");
        if let Some((_, trees)) = entries.first() {
            assert_eq!(trees, expected, "{pid}");
        }
    };
    let mut termination = Vec::new();
    if cfg!(feature = "role-lf") {
        termination.push("E_0206");
    }
    if cfg!(feature = "role-msb") {
        termination.push("E_0209");
    }
    for pid in [21025, 21027] {
        check(
            pid,
            if cfg!(feature = "role-msb") {
                &["E_0286"]
            } else {
                &[]
            },
        );
    }
    for pid in [19009, 19010] {
        check(pid, &termination);
    }
    check(
        19101,
        if cfg!(feature = "role-nb") {
            &["E_0441", "E_0443", "E_3004"]
        } else {
            &[]
        },
    );
    check(
        19102,
        if cfg!(feature = "role-msb") {
            &["E_0442"]
        } else {
            &[]
        },
    );
}

#[test]
fn series_assessments_are_complete_only_in_the_mabis_role() {
    let inventory: Vec<_> = mako_pruefung::answer_trees().collect();
    for (pid, expected) in [
        (21000, &["E_0007", "E_0041", "E_0093"][..]),
        (21001, &["E_0040"]),
        (
            21005,
            &["E_0062", "E_0063", "E_0064", "E_0065", "E_0098", "E_0099"],
        ),
    ] {
        let mut rows = inventory.iter().filter(|(p, _)| *p == pid);
        if cfg!(feature = "role-mabis") {
            assert_eq!(
                rows.next().map(|(_, trees)| trees.as_slice()),
                Some(expected),
                "{pid}"
            );
        }
        assert!(rows.next().is_none(), "{pid}");
    }
}
