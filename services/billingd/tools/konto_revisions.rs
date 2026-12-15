// Compiled alongside Konto's correction helpers in the temporary consumer checkout.
#[tokio::test]
async fn signed_mako_revisions_keep_each_position() {
    let dir = tempfile::tempdir().unwrap();
    let url = std::env::var("KONTO_TEST_POSTGRES").unwrap_or_else(|_| sqlite(&dir));
    let (app, _, _) = service_with(&url, &[("KONTO_SENDERS", &senders().to_string())]).await;
    let fixture = revisions();
    let corrections = fixture["corrections"].as_array().unwrap();
    let steps = std::iter::once(&fixture["original"]).chain(corrections);
    for (index, step) in steps.enumerate() {
        let mut charge = step["charge"].clone();
        charge["account"] = json!(ACCOUNT);
        let event = cloud(
            &format!("reading-{index}"),
            MAKO_SOURCE,
            "rated-charge",
            &charge,
        );
        let events = std::slice::from_ref(&event);
        let (first, retry) =
            tokio::join!(send(&app, MAKO_KEY, events), send(&app, MAKO_KEY, events));
        let mut outcomes = [first, retry].map(|(status, reply)| {
            assert_eq!(status, StatusCode::OK, "{reply}");
            reply["events"][0]["outcome"].as_str().unwrap().to_owned()
        });
        outcomes.sort();
        assert_eq!(outcomes, ["applied", "replayed"], "event {index}");
    }

    let charges = inbox(&app).await;
    assert_eq!(charges.len(), corrections.len() + 1);
    assert_eq!(
        charges[0]["id"],
        fixture["original"]["charge"]["client_reference"]
    );
    for (charge, step) in charges[1..].iter().zip(corrections) {
        assert_eq!(charge["id"], step["charge"]["client_reference"]);
        assert_eq!(
            charge["corrects"],
            fixture["original"]["charge"]["client_reference"]
        );
        assert_eq!(charge["position"], step["position"]);
        assert_eq!(charge["reversal"] == true, step["storno"] == true);
    }
}

#[tokio::test]
async fn mako_reprices_the_revised_quantity() {
    let dir = tempfile::tempdir().unwrap();
    let (app, _) = service(&sqlite(&dir)).await;
    holder(&app).await;
    deliver_sections(&app, &sections()).await;
    let fixture = revisions();
    for step in [&fixture["original"], &fixture["corrections"][0]] {
        let (status, reply) = deliver(&app, TOKEN_P, &[step["charge"].clone()]).await;
        assert_eq!(status, StatusCode::OK, "{reply}");
        put_evidence(&app, step).await;
    }
    let pair = fixture["repriced"].as_array().unwrap();
    assert_eq!(pair.len(), 2);
    let charges = [pair[0]["charge"].clone(), pair[1]["charge"].clone()];
    for count in ["received", "replayed"] {
        let (status, answer) = deliver(&app, TOKEN_P, &charges).await;
        assert_eq!(status, StatusCode::OK, "{answer}");
        assert_eq!(answer[count], 2);
    }
    for step in pair {
        put_evidence(&app, step).await;
    }
    let bill = seal(&app, &december(), "R-2026").await;
    let read = ok(&app, "GET", &format!("/v1/bills/{}", number(&bill)), None).await;
    for (charge, tag) in charges.iter().zip(["Storno", "Neu berechnet"]) {
        let id = charge["client_reference"].as_str().unwrap();
        assert_eq!(read["labels"][id]["tag"], tag);
    }
    assert_eq!(read["bill"]["computed"]["net_total"], "6.36");
}
