//! Prepare SQL literals against each service's migrations in an isolated database.
//! Report schema errors independent of bound parameter types. sqlx supplies
//! types at runtime, so PostgreSQL may legitimately need more type information.
//!
//! Only `format!` expands constants. Report the location of each unresolved
//! capture so reviewers can identify gaps in static coverage.
//!
//! Use `MAKO_CHECK_SQL_URL` or a disposable PostgreSQL container. The guard
//! fails if neither is available.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::process::Command;

/// Postgres SQLSTATEs that mean the schema will not accept the statement.
const BROKEN: &[&str] = &[
    "42703", // undefined_column
    "42P01", // undefined_table
    "42601", // syntax_error — reached here as a column/expression count mismatch
    "42P10", // invalid_column_reference
];

/// The container this runs against.
const IMAGE: &str = "postgres:17-alpine";

/// One SQL literal and where it is written.
struct Statement {
    file: String,
    line: usize,
    sql: String,
}

/// Check every service's SQL against its own schema.
///
/// Returns `true` when every statement prepares.
pub fn run(workspace_root: &Path) -> bool {
    let services = workspace_root.join("services");
    let mut names: Vec<String> = Vec::new();
    let Ok(entries) = std::fs::read_dir(&services) else {
        eprintln!("check-sql: no services directory at {}", services.display());
        return false;
    };
    for entry in entries.flatten() {
        if migrations(&entry.path()).is_empty() {
            continue;
        }
        names.push(entry.file_name().to_string_lossy().into_owned());
    }
    names.sort();
    if names.is_empty() {
        eprintln!("check-sql: no service carries a schema");
        return false;
    }

    let Some(guard) = Postgres::open() else {
        return false;
    };

    let mut failed = false;
    let mut totals = (0usize, 0usize);
    for name in &names {
        let dir = services.join(name);
        let (statements, interpolated) = collect(&dir, workspace_root);
        totals.0 += statements.len();
        totals.1 += interpolated;
        match guard.check(name, &migrations(&dir), &sdk_schemas(&dir), &statements) {
            Ok(broken) if broken.is_empty() => {
                println!(
                    "  {name:<14} {:>4} statement(s) prepared, {interpolated} unresolved",
                    statements.len()
                );
            }
            Ok(broken) => {
                failed = true;
                println!(
                    "  {name:<14} {:>4} statement(s), {} REFUSED",
                    statements.len(),
                    broken.len()
                );
                for line in broken {
                    println!("      {line}");
                }
            }
            Err(e) => {
                failed = true;
                println!("  {name:<14} could not be checked: {e}");
            }
        }
    }

    if totals.1 > 0 {
        eprintln!(
            "check-sql: {} unresolved SQL captures. Bind runtime values as parameters.",
            totals.1
        );
        return false;
    }
    if failed {
        eprintln!(
            "\ncheck-sql: a statement names something its schema does not have, or an \
             argument list that does not match its target.\n\
             `sqlx::query` prepares at run time, so this fails on the request, not the build."
        );
        return false;
    }
    println!(
        "check-sql: {} statement(s) across {} service(s) prepare against their own schema; \
         {} could not be resolved",
        totals.0,
        names.len(),
        totals.1
    );
    true
}

/// The migration files of one service, in the order they apply.
/// The `mako_service` schemas a service runs at boot, as `(ensure_schema call,
/// file holding its SCHEMA)`: the outbox, and the webhook tables after it.
const SDK_SCHEMAS: &[(&str, &str)] = &[
    ("outbox::ensure_schema", "crates/mako-service/src/outbox.rs"),
    (
        "subscriptions::ensure_schema",
        "crates/mako-service/src/subscriptions/store.rs",
    ),
];

/// The files of the `mako_service` schemas this service runs at boot, in
/// [`SDK_SCHEMAS`] order.
///
/// Read off the source rather than listed here, so a service that starts or
/// stops emitting through the outbox is covered without a second edit.
fn sdk_schemas(dir: &Path) -> Vec<&'static str> {
    let mut sources = Vec::new();
    collect_rs(&dir.join("src"), &mut sources);
    let texts: Vec<String> = sources
        .iter()
        .filter_map(|p| std::fs::read_to_string(p).ok())
        .collect();
    SDK_SCHEMAS
        .iter()
        .filter(|(call, _)| texts.iter().any(|t| t.contains(call)))
        .map(|(_, file)| *file)
        .collect()
}

/// The DDL behind a `mako_service` `SCHEMA` constant in `file`, read out of
/// the source.
///
/// Textually, not by depending on `mako-service`: `xtask` would otherwise pull
/// in axum, sqlx and reqwest to read one string, and reading the literal that
/// ships is the stronger check anyway.
fn sdk_schema(file: &str) -> Result<String, String> {
    const OPEN: &str = "pub const SCHEMA: &str = \"";
    let src = std::fs::read_to_string(file).map_err(|e| format!("{file}: {e}"))?;
    let at = src
        .find(OPEN)
        .ok_or_else(|| format!("{file}: no `pub const SCHEMA`"))?
        + OPEN.len();
    let rest = &src[at..];
    // The SQL carries no double quote, so the closing `";` is unambiguous.
    let end = rest
        .find("\";")
        .ok_or_else(|| format!("{file}: SCHEMA literal is unterminated"))?;
    // A leading `\` + newline is Rust's line continuation, not SQL.
    Ok(rest[..end].trim_start_matches('\\').trim_start().to_owned())
}

/// Every `.rs` file under `dir`.
fn collect_rs(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect_rs(&path, out);
        } else if path.extension().is_some_and(|e| e == "rs") {
            out.push(path);
        }
    }
}

fn migrations(dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for sub in ["migrations", "src/migrations"] {
        let Ok(entries) = std::fs::read_dir(dir.join(sub)) else {
            continue;
        };
        out.extend(
            entries
                .flatten()
                .map(|e| e.path())
                .filter(|p| p.extension().is_some_and(|e| e == "sql")),
        );
    }
    out.sort();
    out
}

/// Every SQL statement handed to SQLx or a Meterstore application statement in the service's
/// sources, with the constants an assembled one interpolates resolved.
///
/// Returns the statements and how many call sites could not be resolved.
fn collect(dir: &Path, workspace_root: &Path) -> (Vec<Statement>, usize) {
    let mut files = Vec::new();
    walk(&dir.join("src"), &mut files);
    files.sort();

    // A `format!` in a query is always a fragment the crate holds as a `const`
    // — a column list, a terminal-state set. Reading those makes the assembled
    // statement checkable, which is most of what the service's own SQL is: the
    // `format!` sites are 12 % of the call sites and every one of the process
    // read model's.
    //
    // Scoped to the file that writes the query, then to the crate — but only
    // for a name the crate defines once. Half a dozen `marktd` modules each
    // hold their own `SELECT_COLS`, and a flat map resolves every one of them
    // to whichever was read last — a column list from `subscriptions` lands in
    // a query against `partners`.
    let sources: Vec<(PathBuf, String)> = files
        .iter()
        .filter_map(|f| std::fs::read_to_string(f).ok().map(|s| (f.clone(), s)))
        .collect();
    let mut everywhere: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for (_, src) in &sources {
        for (name, value) in file_consts(src) {
            everywhere.entry(name).or_default().insert(value);
        }
    }
    let unambiguous: BTreeMap<String, String> = everywhere
        .into_iter()
        .filter(|(_, values)| values.len() == 1)
        .map(|(name, values)| {
            (
                name,
                values.into_iter().next().expect("one value by the filter"),
            )
        })
        .collect();

    let mut out = Vec::new();
    let mut unresolved = 0usize;
    for (file, src) in &sources {
        let rel = file
            .strip_prefix(workspace_root)
            .unwrap_or(file)
            .display()
            .to_string();
        let mut consts = unambiguous.clone();
        consts.extend(file_consts(src));
        for (at, fragment) in call_sites(src) {
            let line = src[..at].matches('\n').count() + 1;
            let Some(sql) = resolve(fragment, &consts) else {
                eprintln!("  {rel}:{line}: unresolved SQL interpolation");
                unresolved += 1;
                continue;
            };
            if !starts_a_statement(&sql) {
                continue;
            }
            out.push(Statement {
                file: rel.clone(),
                line,
                sql,
            });
        }
    }
    (out, unresolved)
}

/// Every `const NAME: &str = "…";` in one source file.
fn file_consts(src: &str) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    let mut from = 0;
    while let Some(at) = src[from..].find("const ") {
        let start = from + at + "const ".len();
        from = start;
        let Some(colon) = src[start..].find(':') else {
            break;
        };
        let name = src[start..start + colon].trim();
        if name.is_empty() || !name.chars().all(|c| c.is_ascii_uppercase() || c == '_') {
            continue;
        }
        let Some(eq) = src[start..].find('=') else {
            continue;
        };
        let mut i = start + eq + 1;
        while src[i..].starts_with(char::is_whitespace) {
            i += 1;
        }
        if let Some(value) = read_literal(&src[i..]) {
            out.insert(name.to_owned(), value);
        }
    }
    out
}

/// Substitute the `{NAME}` captures of an assembled statement.
///
/// `None` when a placeholder names something this cannot resolve — a runtime
/// value rather than a constant. Those are counted, never guessed at.
fn resolve(fragment: Fragment, consts: &BTreeMap<String, String>) -> Option<String> {
    let sql = fragment.text;
    // In a plain literal braces belong to PostgreSQL, including JSON paths.
    let Some(bindings) = fragment.bindings else {
        return Some(sql);
    };
    let mut out = String::with_capacity(sql.len());
    let mut rest = sql.as_str();
    while let Some(open) = rest.find(['{', '}']) {
        out.push_str(&rest[..open]);
        rest = &rest[open..];
        if rest.starts_with("{{") || rest.starts_with("}}") {
            out.push_str(&rest[..1]);
            rest = &rest[2..];
            continue;
        }
        let capture = rest.strip_prefix('{')?;
        let (name, tail) = capture.split_once('}')?;
        out.push_str(consts.get(bindings.get(name).map_or(name, String::as_str))?);
        rest = tail;
    }
    out.push_str(rest);
    Some(out)
}

const CALLS: &[&str] = &[
    "ApplicationStatement::new(",
    "sqlx::query(",
    "sqlx::query_as(",
    "sqlx::query_scalar(",
    "sqlx::query_as::",
    "sqlx::query_scalar::",
];

fn starts_a_statement(sql: &str) -> bool {
    let word = sql
        .split_whitespace()
        .next()
        .unwrap_or_default()
        .to_ascii_uppercase();
    matches!(
        word.as_str(),
        "SELECT" | "INSERT" | "UPDATE" | "DELETE" | "WITH" | "VALUES"
    )
}

/// One statement as written, with the `name = expr` arguments that bind its
/// captures.
struct Fragment {
    text: String,
    /// Capture name → the last path segment of what it is bound to.
    bindings: Option<BTreeMap<String, String>>,
}

/// The `name = path::CONST` arguments following a `format!` literal.
///
/// Only the last segment is kept: the constants are looked up by their own
/// name, so `crate::pg::projection::TERMINAL_STATE_SQL` and a local
/// `TERMINAL_STATE_SQL` resolve alike.
fn bindings(after_literal: &str) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    // Limit captures to the current macro so a later query cannot supply them.
    let arguments = after_literal
        .split([')', ']', '}'])
        .next()
        .unwrap_or_default();
    for argument in arguments.split(',') {
        let Some((name, value)) = argument.split_once('=') else {
            continue;
        };
        let name = name.trim();
        if name.is_empty() || !name.chars().all(|c| c.is_ascii_lowercase() || c == '_') {
            continue;
        }
        let value = value.trim();
        if let Some(last) = value.rsplit("::").next()
            && last.chars().all(|c| c.is_ascii_uppercase() || c == '_')
            && !last.is_empty()
        {
            out.insert(name.to_owned(), last.to_owned());
        }
    }
    out
}

/// The statement text of each SQLx or Meterstore call, whether it is written as a
/// literal or assembled with `format!`.
fn call_sites(src: &str) -> Vec<(usize, Fragment)> {
    let mut out = Vec::new();
    for call in CALLS {
        let mut from = 0;
        while let Some(at) = src[from..].find(call) {
            let mut i = from + at + call.len();
            if call.ends_with("::")
                && let Some(open) = src[i..].find('(')
            {
                i += open + 1;
            }
            while src[i..].starts_with(char::is_whitespace) {
                i += 1;
            }
            // `sql::dynamic(…)` is the runtime-built statement's assertion, not
            // the statement: read what it wraps.
            for wrapper in ["mako_service::sql::dynamic(", "crate::sql::dynamic("] {
                if src[i..].starts_with(wrapper) {
                    i += wrapper.len();
                    while src[i..].starts_with(char::is_whitespace) {
                        i += 1;
                    }
                }
            }
            // `format!(<literal>, …)` — the literal is the statement, its
            // `{NAME}` captures resolved from the crate's constants. A capture
            // can also be bound by a trailing `name = path::CONST` argument,
            // which is the same constant reached by its path.
            let format_call = ["&format!", "format!"]
                .into_iter()
                .find(|f| src[i..].starts_with(f));
            if let Some(f) = format_call {
                let mut j = i + f.len();
                while src[j..].starts_with(char::is_whitespace) {
                    j += 1;
                }
                j += 1; // the opening delimiter
                while src[j..].starts_with(char::is_whitespace) {
                    j += 1;
                }
                if let Some((body, len)) = literal_with_len(&src[j..]) {
                    out.push((
                        j,
                        Fragment {
                            text: body,
                            bindings: Some(bindings(&src[j + len..])),
                        },
                    ));
                }
            } else if let Some(body) = read_literal(&src[i..]) {
                out.push((
                    i,
                    Fragment {
                        text: body,
                        bindings: None,
                    },
                ));
            }
            from = from + at + call.len();
        }
    }
    out.sort_by_key(|(at, _)| *at);
    out
}

/// A Rust string literal at the start of `s`: `r"…"`, `r#"…"#`, or `"…"`.
fn read_literal(s: &str) -> Option<String> {
    literal_with_len(s).map(|(body, _)| body)
}

fn literal_with_len(s: &str) -> Option<(String, usize)> {
    let bytes = s.as_bytes();
    if bytes.first() == Some(&b'r') {
        let hashes = s[1..].bytes().take_while(|b| *b == b'#').count();
        if bytes.get(1 + hashes) != Some(&b'"') {
            return None;
        }
        let open = 1 + hashes + 1;
        let close = format!("\"{}", "#".repeat(hashes));
        let end = s[open..].find(&close)? + open;
        return Some((s[open..end].to_owned(), end + close.len()));
    }
    if bytes.first() == Some(&b'"') {
        let mut i = 1;
        let mut body = String::new();
        while i < s.len() {
            match s.as_bytes()[i] {
                b'\\' => {
                    match s.as_bytes().get(i + 1) {
                        Some(b'n') => body.push('\n'),
                        Some(b'"') => body.push('"'),
                        Some(b'\\') => body.push('\\'),
                        Some(b'\n') => {}
                        _ => return None,
                    }
                    i += 2;
                }
                b'"' => return Some((body, i + 1)),
                _ => {
                    let ch = s[i..].chars().next()?;
                    body.push(ch);
                    i += ch.len_utf8();
                }
            }
        }
    }
    None
}

fn walk(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            walk(&path, out);
        } else if path.extension().is_some_and(|e| e == "rs") {
            out.push(path);
        }
    }
}

/// Whether a `psql` client is on `PATH`.
fn psql_available() -> bool {
    Command::new("psql")
        .arg("--version")
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

fn docker_available() -> bool {
    Command::new("docker")
        .arg("info")
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

/// Environment variable naming an already-running server.
///
/// Set it and `check-sql` connects with `psql "$URL"` instead of starting a
/// container of its own. That is what lets CI run this gate: a GitHub runner
/// has no Docker daemon a job can `docker exec` into reliably, but
/// `services: postgres` gives it a server on a port and `psql` on `PATH`.
const URL_ENV: &str = "MAKO_CHECK_SQL_URL";

/// Where the statements are prepared.
///
/// `Container` owns the server and removes it on drop. `Url` borrows one this
/// process did not start, so dropping it does nothing — deleting someone
/// else's database is not this guard's business.
enum Postgres {
    /// A throwaway container, removed when this value is dropped.
    Container(String),
    /// A server reachable at this URL, started and owned elsewhere.
    Url(String),
}

impl Postgres {
    /// The server to prepare against, or `None` when neither is available.
    fn open() -> Option<Self> {
        if let Ok(url) = std::env::var(URL_ENV)
            && !url.trim().is_empty()
        {
            if !psql_available() {
                eprintln!(
                    "check-sql: {URL_ENV} is set but `psql` is not on PATH — install the \
                     PostgreSQL client, or unset {URL_ENV} to use a container."
                );
                return None;
            }
            println!("check-sql: preparing against the server named by {URL_ENV}");
            return Some(Self::Url(url));
        }
        if !docker_available() {
            eprintln!(
                "check-sql: needs a Docker daemon to start {IMAGE}, or {URL_ENV} pointing \
                 at a running server, and has not run.\n\
                 This is a skip, not a pass — start Docker and run it again."
            );
            return None;
        }
        Self::start()
    }

    /// The command that feeds a script to the server on stdin.
    ///
    /// Streams merged through `sh -c` in both cases: `\echo` writes the marker
    /// to stdout and an error goes to stderr, so reading them apart loses the
    /// interleaving that says which statement failed.
    fn psql(&self) -> Command {
        match self {
            Self::Container(id) => {
                let mut c = Command::new("docker");
                c.args([
                    "exec",
                    "-i",
                    id,
                    "sh",
                    "-c",
                    "psql -U postgres -q -f - 2>&1",
                ]);
                c
            }
            Self::Url(url) => {
                let mut c = Command::new("sh");
                // The URL is an operator-supplied connection string; single-quote
                // it so a `&` or `?` in a password cannot reach the shell.
                c.args([
                    "-c",
                    &format!("psql '{}' -q -f - 2>&1", url.replace('\'', r"'\''")),
                ]);
                c
            }
        }
    }

    fn start() -> Option<Self> {
        let started = Command::new("docker")
            .args([
                "run",
                "-d",
                "--rm",
                "-e",
                "POSTGRES_PASSWORD=check-sql",
                IMAGE,
            ])
            .stderr(std::process::Stdio::inherit())
            .output()
            .ok()?;
        if !started.status.success() {
            eprintln!("check-sql: could not start {IMAGE}");
            return None;
        }
        let id = String::from_utf8(started.stdout).ok()?;
        let id = id.trim();
        let guard = Self::Container(id.to_owned());
        for _ in 0..60 {
            let ready = Command::new("docker")
                .args(["exec", id, "pg_isready", "-U", "postgres"])
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status();
            if ready.is_ok_and(|s| s.success()) {
                return Some(guard);
            }
            std::thread::sleep(std::time::Duration::from_millis(500));
        }
        eprintln!("check-sql: {IMAGE} did not become ready");
        None
    }

    /// Apply one service's schema to a fresh database and prepare every
    /// statement, returning the ones the server refuses.
    ///
    /// `sdk` applies the `mako_service` schemas the service runs — the outbox,
    /// the webhook tables. That DDL is a Rust constant run by `ensure_schema`
    /// during the daemon's `migrate()`, not a file under `migrations/`, so
    /// without it `event_outbox` or `webhook_deliveries` is absent here and every statement against it prepares against a schema the
    /// running service does not have — and the DDL itself first reaches a server
    /// at startup, where a mistake is eight daemons that will not boot.
    fn check(
        &self,
        service: &str,
        migrations: &[PathBuf],
        sdk: &[&str],
        statements: &[Statement],
    ) -> Result<Vec<String>, String> {
        let mut script = String::from("\\set ON_ERROR_STOP off\n\\set VERBOSITY verbose\n");
        script.push_str("DROP SCHEMA IF EXISTS public CASCADE;\nCREATE SCHEMA public;\n");
        for file in sdk {
            script.push_str(&sdk_schema(file)?);
            script.push('\n');
        }
        for path in migrations {
            let sql = std::fs::read_to_string(path).map_err(|e| e.to_string())?;
            script.push_str(&sql);
            script.push('\n');
        }
        if service == "edmd" {
            // Meterstore 0.25 creates this transaction-local relation for
            // application statements (src/statement.rs, OUTCOME_DDL).
            script.push_str(
                r#"CREATE TEMP TABLE meterstore_written (
                    malo_id text, obis_code text, "from" timestamptz, "to" timestamptz,
                    identity jsonb, effect text, value numeric, unit text, quality text,
                    version numeric, version_scope text, recorded_at timestamptz,
                    prior_value numeric, prior_unit text, prior_quality text, prior_version numeric
                );
"#,
            );
        }
        // A marker line before each statement, so a `psql` error can be traced
        // back to the source line that wrote it.
        for (i, s) in statements.iter().enumerate() {
            script.push_str(&format!("\\echo @@{i}\nPREPARE p{i} AS {};\n", s.sql));
            script.push_str(&format!("DEALLOCATE p{i};\n"));
        }

        let out = self
            .psql()
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .and_then(|mut child| {
                use std::io::Write as _;
                child
                    .stdin
                    .take()
                    .expect("piped stdin")
                    .write_all(script.as_bytes())?;
                child.wait_with_output()
            })
            .map_err(|e| format!("{service}: psql: {e}"))?;

        let text = String::from_utf8_lossy(&out.stdout).into_owned();
        let mut broken = Vec::new();
        let mut at: Option<usize> = None;
        let mut seen: BTreeMap<usize, ()> = BTreeMap::new();
        for line in text.lines() {
            if let Some(rest) = line.strip_prefix("@@") {
                at = rest.trim().parse().ok();
                continue;
            }
            let Some(rest) = line.split_once("ERROR:  ").map(|(_, r)| r) else {
                continue;
            };
            let Some((code, message)) = rest.split_once(": ") else {
                continue;
            };
            if !BROKEN.contains(&code) {
                continue;
            }
            let Some(i) = at.filter(|i| *i < statements.len()) else {
                continue;
            };
            if seen.insert(i, ()).is_some() {
                continue;
            }
            let s = &statements[i];
            broken.push(format!(
                "{}:{} — {message} ({code})\n        {}",
                s.file,
                s.line,
                s.sql.split_whitespace().collect::<Vec<_>>().join(" ")
            ));
        }
        Ok(broken)
    }
}

impl Drop for Postgres {
    fn drop(&mut self) {
        // Only a container this process started. A `Url` server belongs to
        // whoever started it.
        if let Self::Container(id) = self {
            let _ = Command::new("docker")
                .args(["stop", id])
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status();
        }
    }
}

#[test]
fn postgres_braces_are_only_captures_in_format_macros() {
    let src = r#"
        ApplicationStatement::new("DELETE FROM audit WHERE tenant = $1");
        sqlx::query("SELECT '{}'::jsonb, '{path}'");
        sqlx::query(&format!("SELECT {path}, '{{}}'", path = schema::COLS));
        sqlx::query(&format!("SELECT {unknown}"));
    "#;
    let constants = BTreeMap::from([("COLS".to_owned(), "id".to_owned())]);
    let results: Vec<_> = call_sites(src)
        .into_iter()
        .map(|(_, f)| resolve(f, &constants))
        .collect();
    assert_eq!(
        results,
        [
            Some("DELETE FROM audit WHERE tenant = $1".into()),
            Some("SELECT '{}'::jsonb, '{path}'".into()),
            Some("SELECT id, '{}'".into()),
            None
        ]
    );
}
