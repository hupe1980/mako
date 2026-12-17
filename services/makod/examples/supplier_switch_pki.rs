//! Generate isolated development material for the three supplier-switch participants.
use anyhow::{Context as _, Result};
use asx::testkit::pki::{KeyAlg, TestCa, published_crl};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use std::{
    fmt::Write as _,
    fs,
    path::{Path, PathBuf},
};

const PARTIES: [(&str, &str, &str); 3] = [
    ("lfn", "9900357000028", "LF"),
    ("nb", "9900357000004", "NB"),
    ("lfa", "4012345000024", "LF"),
];

fn main() -> Result<()> {
    let Some(output) = std::env::args_os().nth(1) else {
        let scratch = tempfile::tempdir()?;
        return generate(scratch.path());
    };
    let dir = PathBuf::from(output);
    if let Some(parent) = dir.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::create_dir(&dir).context("create a fresh directory for this estate")?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o700))?;
    }
    generate(&dir)
}

fn generate(dir: &Path) -> Result<()> {
    let public = dir.join("public");
    fs::create_dir(&public)?;
    let certs = TestCa::sm_pki();
    let signer = certs.crl_signer("CCRL-S(Root)", KeyAlg::EcBrainpoolP256r1);
    fs::write(public.join("root.pem"), certs.cert_pem())?;
    fs::write(public.join("crl-signer.pem"), signer.cert_pem())?;
    let crl = published_crl(certs.crl_url()).context("missing root CRL")?;
    fs::write(
        public.join(
            certs
                .crl_url()
                .rsplit('/')
                .next()
                .context("missing CRL filename")?,
        ),
        &crl,
    )?;
    let encoded = STANDARD.encode(crl);
    let mut pem = String::from("-----BEGIN X509 CRL-----\n");
    for line in encoded.as_bytes().chunks(64) {
        writeln!(pem, "{}", std::str::from_utf8(line)?)?;
    }
    pem.push_str("-----END X509 CRL-----\n");
    fs::write(public.join("root-crl.pem"), pem)?;
    let start =
        time::OffsetDateTime::now_utc().format(&time::format_description::well_known::Rfc3339)?;
    let mut proxy = String::from(
        "events {}\nhttp {\n  server { listen 80; root /pki; location / { return 404; } location ~ ^/[a-f0-9]+\\.crl$ { try_files $uri =404; } }\n",
    );
    for (name, id, role) in PARTIES {
        let local = dir.join(name);
        fs::create_dir(&local)?;
        let url = format!("https://{name}.switch.test/as4/inbox/{id}");
        let party = certs.bdew_party_at(id, &url);
        for (purpose, pair) in [
            ("sign", party.signing),
            ("enc", party.encryption),
            ("tls", party.tls),
        ] {
            fs::write(public.join(format!("{name}-{purpose}.pem")), pair.cert_pem)?;
            fs::write(local.join(format!("{purpose}.key")), pair.key_pem)?;
        }
        let mut cfg = format!(
            r#"[deployment]
tenant = "musterstadt-{name}"
rollen = ["{}-strom"]
[http]
addr = "0.0.0.0:8080"
auth_keys = ["erp-operator=dev-{name}-operator"]
[authz]
permit_all = true
[storage]
data_dir = "/var/lib/makod"
[development]
clock = "simulated:{start}"
[development.as4_routes]
"lfn.switch.test" = "172.30.58.2:443"
"nb.switch.test" = "172.30.58.2:443"
"lfa.switch.test" = "172.30.58.2:443"
"crl.testkit.example" = "172.30.58.2:80"
[[party]]
mp_id = "{id}"
roles = ["{role}"]
primary = true
[party.as4]
signing_cert_pem_file = "/pki/{name}-sign.pem"
signing_key_pem_file = "/identity/sign.key"
encryption_cert_pem_file = "/pki/{name}-enc.pem"
encryption_key_pem_file = "/identity/enc.key"
tls_cert_pem_file = "/pki/{name}-tls.pem"
tls_key_pem_file = "/identity/tls.key"
[as4]
addr = "0.0.0.0:4080"
message_id_domain = "{name}.switch.test"
trust_anchor_pem_file = "/pki/root.pem"
crl_signer_pem_file = "/pki/crl-signer.pem"
"#,
            role.to_ascii_lowercase()
        );
        for (other, peer, _) in PARTIES.into_iter().filter(|(p, _, _)| *p != name) {
            writeln!(
                cfg,
                r#"[[as4.partner]]
mp_id = "{peer}"
endpoint = "https://{other}.switch.test/as4/inbox/{peer}"
encryption_cert_pem_file = "/pki/{other}-enc.pem"
signing_cert_pem_files = ["/pki/{other}-sign.pem"]"#
            )?;
        }
        let signing_key = STANDARD.encode(uuid::Uuid::new_v4().as_bytes());
        writeln!(
            cfg,
            r#"[erp]
webhook_url = "http://host.docker.internal:18900/{name}"
webhook_secret = "whsec_{signing_key}""#
        )?;
        if name == "nb" {
            writeln!(
                cfg,
                r#"[marktd]
url = "http://marktd:8180"
api_key = "dev-nb-master-data"
webhook_secret = "dev-nb-cache-updates""#
            )?;
        }
        fs::write(local.join("makod.toml"), cfg)?;
        writeln!(
            proxy,
            r#"  server {{
    listen 443 ssl;
    server_name {name}.switch.test;
    ssl_protocols TLSv1.2 TLSv1.3;
    ssl_ecdh_curve brainpoolP256r1:brainpoolP384r1:prime256v1;
    ssl_ciphers ECDHE-ECDSA-AES128-GCM-SHA256:ECDHE-ECDSA-AES256-GCM-SHA384;
    ssl_certificate /pki/{name}-tls.pem;
    ssl_certificate_key /keys/{name}.key;
    ssl_client_certificate /pki/root.pem;
    ssl_crl /pki/root-crl.pem;
    ssl_verify_client on;
    client_max_body_size 16m;
    location = /as4/inbox/{id} {{ proxy_pass http://{name}:4080; }}
    location / {{ return 404; }}
  }}"#
        )?;
    }
    fs::write(dir.join("nginx.conf"), proxy + "}\n")?;
    Ok(())
}
